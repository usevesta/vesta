# The hub on the Android wall tablet

How the app (`apps/tauri`, built with `--features hub`) keeps the home running on an Android
tablet that is both the wall panel and the Hub, and where Android stops it without Device
Owner; and how phones reach it ([Phones](#phones)). Code: `apps/tauri/plugins/panel/android/src/main/java/` (`HomeService.kt`,
`HomeScreen.kt`, `KeepRunning.kt`, `PanelPlugin.kt`), `apps/tauri/src-tauri/src/android_home.rs`,
`apps/tauri/src-tauri/src/kiosk/android.rs`.

## Where the hub runs

Tauri starts the app's Rust side when the process's **first activity** is created
(`ProcessLifecycleOwner` → `Rust.onFirstActivityCreate`), and ends the process
(`process::exit`) when its last window is destroyed. The hub runs inside that Rust side, so it
can only start with the panel. Nothing in this change alters that entry point.

Before this change the process had nothing but the activity to keep it alive. Measured on the
Android 15 emulator (Pixel Tablet image) with `adb` and the hub's `/api/v1/health`:

| Situation | Before | Now |
|---|---|---|
| Screen off, on power | answers (process "top sleeping", oom 0) | answers |
| Screen off, battery, Doze forced (`dumpsys deviceidle force-idle`) | **no answer**, even on loopback: top-sleeping apps lose their network in Doze | answers (foreground service, oom 50; with or without the battery exemption) |
| App in the background | answers while it is the "previous app" (oom 700); first to be killed, and frozen once another app is opened | answers (oom 50, later 200) |
| `am kill` in the background | process killed; home gone until someone opens the app | nothing killed (`am kill` only kills background processes) |
| Task swiped away from Recents (`am stack remove`) | process killed ("remove task") | process kept, window destroyed; the panel opens again with the app |
| Rotation | fine (`configChanges`) | fine |
| Real process death (`kill -9` as the app's user) | home gone until someone opens the app | see "When Android kills it" |
| `am force-stop` | everything stops | everything stops, unless VESTA is the tablet's Home screen |
| Tablet restarts | nothing starts | nothing starts, unless VESTA is the tablet's Home screen |

## What keeps it running

- **A foreground service** (`HomeService`, type `connectedDevice`: a hub watching and
  controlling devices over the home's network, no time limit). The Rust side starts it right
  after the hub starts (while the panel is on screen, as Android 12+ requires) and stops it
  when the hub stops. It keeps the process at foreground priority: not frozen, not killed for
  memory before almost anything else, and with its network in Doze.
- **Its notice**: "Your home is running on this screen" / "Tu casa está funcionando en esta
  pantalla", low importance (no sound, in the "Silent" group). It is shown only while the hub
  runs; if the hub stops for any reason, the Rust side stops the service and the notice goes.
  Android 13+ also lists VESTA under "Active apps" in quick settings, where the person can
  stop it (that stops the home until VESTA is opened again).
- **Locks while it runs**: a partial wake lock (the hub answers the panel and phones and asks
  devices for their state all night; the tablet is on mains power), Wi-Fi's multicast lock
  (devices announce themselves by broadcast or multicast, which Wi-Fi drops with the screen off
  otherwise), and a high-performance Wi-Fi lock, which keeps Wi-Fi out of power save up to
  Android 13 and is a screen-on low-latency lock from Android 14 on.
- **The window can go and come back**: when Android destroys the panel's window while the hub
  runs (the task swiped away, "Don't keep activities", the panel moving between the app and the
  Home screen), the shell keeps the process (`RunEvent::ExitRequested` is prevented) and opens
  the window again, signed in with a fresh one-time code, when an activity comes back. Each
  reopened window gets a new label (`main-1`, `main-2`, ...; see `local-session.md`, "The app
  shell").
- **If Android stops the service** while the hub runs, the hub stops cleanly and the app closes:
  the home never runs behind a notice that is gone.

## What the person is asked (once)

Once the home is set up (right after the first run, which takes the whole screen and is not
interrupted), the panel offers, once per screen, two of Android's own questions, each with one
sentence on why (Settings, "This screen" keeps them afterwards). The service runs from the first
start, first run included; on Android 13+ its notice only shows once notifications are allowed.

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

- After a **power cut**, Android starts the Home screen when the tablet has started: the panel,
  and so the hub, are back about a second after boot, signed in.
- **`am force-stop`**: Android restarts the Home screen at once (about a second).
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
with the process. Android restarts the sticky service in a new process about a second later, but
the service cannot start the hub: our Rust side only starts with an activity, and Android 10+
forbids starting an activity from the background.

- With VESTA as the Home screen and no other Home screen still open (the normal state after the
  tablet started with VESTA as Home), Android restarts VESTA's Home screen at once: the hub
  answers again after about a second.
- If the tablet's own Home screen is still running (someone used it since the tablet started),
  Android shows that one instead, and VESTA comes back with the next press of the Home button.
  The restarted service may not reopen the panel itself, not even as the default Home app (seen
  on Android 15: "Background activity launch blocked").
- Otherwise, 15 seconds after the restart, the service shows "Your home stopped on this screen.
  Tap to start it again." (never claiming it runs); tapping it opens the panel and starts the
  home.

## What only Device Owner (or a second entry point) can do

Without Device Owner, Android lets VESTA keep running and come back where described above, and
no more: it cannot start the hub after a restart unless it is the Home screen, cannot reopen the
panel from the background, cannot survive a force-stop as a normal app, and cannot stop the
person from stopping it in "Active apps". Device Owner (v2: provisioning, LockTask, silent
updates) adds a locked kiosk and starting from the background.

### Next step: start the hub from the service

What would make the home independent of the panel entirely: a second entry point into the Rust
library that the service calls, so the hub runs before anyone unlocks or opens anything, after a
restart without VESTA being the Home screen, and when Android restarts the service after a crash.
It takes:

- a JNI function exported by `libvesta_app_lib.so` (`Java_com_usevesta_panel_…`), called by
  `HomeService` with the app's data folder. That needs `unsafe` (the exported symbol and the JNI
  types) and the `jni` crate as a direct dependency; the workspace denies `unsafe_code`, so the
  exception would be one small module, `#[allow(unsafe_code)]`, with nothing but argument
  conversion in it;
- the hub as a process-wide singleton that whichever comes first (service or panel) starts, and
  that the panel attaches to for its sign-in codes; the embedded UI read from Tauri's generated
  context instead of the running app's asset resolver;
- a `BOOT_COMPLETED` receiver that starts the service (allowed for `connectedDevice` on Android
  15).

Its value has arrived: the app's hub now serves phones too (below), so a hub that runs only
while the panel has been opened since the tablet started leaves phones without their home after
a crash or a restart that did not bring the panel back. It belongs in its own pull request.

## Phones

The app runs the home's link to its phones in the same process and from the same folder as the
hub (`apps/tauri/src-tauri/src/hub.rs`, as `vesta-hubd --home` does: `docs/architecture/pairing.md`):
the home's key, its phones, the link's port and the lookup secret in `/data/user/0/com.usevesta.app/`,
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
adb emu redir add udp:47734:<the link's port>   # in link.json: adb shell run-as com.usevesta.app cat link.json
# read the code from a screenshot (adb exec-out screencap -p > code.png), point the link at the
# forwarded port, and join with the phone example; then: adb emu redir del udp:47734
```

Rewriting the link's address takes a few lines with `vesta_link::PairingPayload`
(`from_link`, `addrs`, `to_link`); there is no committed tool for it. Taking the emulator off the
network to see the "no network" state does not work without root (airplane mode leaves its
`eth0` up); a unit test covers it (`vesta-link`, `host.rs`).
