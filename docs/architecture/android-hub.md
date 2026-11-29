# The hub on the Android wall tablet

How the app (`apps/tauri`, built with `--features hub`) keeps the home running on an Android
tablet that is both the wall panel and the Hub, and where Android stops it without Device
Owner. Code: `apps/tauri/plugins/panel/android/src/main/java/` (`HomeService.kt`,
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

Its value arrives with phones wired into the app: today the app's hub serves only its own
panel, so a hub running without the panel on screen helps nobody yet. It should come with that
work, in its own pull request.
