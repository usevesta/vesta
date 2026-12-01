# VESTA

[![CI](https://github.com/usevesta/vesta/actions/workflows/ci.yml/badge.svg)](https://github.com/usevesta/vesta/actions/workflows/ci.yml)

Local-first smart home wall panel built with Tauri v2, Rust and React. An appliance, not a
platform: install it, scan a QR code, hang it on the wall.

- **Everything that controls the home runs locally**, on the panel itself (an Android tablet)
  or on a small headless hub (`vesta-hubd`). No cloud account is needed to switch a light.
- **Brand-free by design**: devices are described by capabilities (on/off, level, cover, fan,
  ...) modeled after Matter; each protocol lives in its own driver crate.
- **The UI is data**: pages and widgets come from a dashboard the home serves, rendered through
  a widget registry and themed with CSS variables only.
- **Set up from the screen, never from files**: a new installation walks you through naming the
  home, choosing a settings PIN, bringing your things in and making the first screen; afterwards
  "Connect an app" brings in the things a household already uses with another app, "Things in your home" renames them, moves them to a room or
  removes them, "Add a phone" pairs a phone by scanning a code, and holding a tile rearranges
  the screen. The first two are early: see
  [Setting up from the screen](#setting-up-from-the-screen).
- **If VESTA fails, the home keeps working** like a normal home.

Architecture notes and the roadmap live in [`docs/`](docs/); contributor rules are in
[`AGENTS.md`](AGENTS.md).

## Install and follow the screen

A new installation is a real, empty home. Open the panel and follow the screen: the language, the
home's name, a settings PIN, the things to bring in from an app, the first screen. Nothing to write
by hand. See [`docs/architecture/first-run.md`](docs/architecture/first-run.md).

**A headless hub** (a Linux box, or this computer), with everything in one folder:

```sh
cd web && pnpm install && pnpm build && cd ..
cargo run --release -p vesta-hubd -- --home ~/vesta-home --ui web/dist
```

Open the sign-in link it prints (it works once, within 60 s) in a browser on the same machine. The
folder is created readable by you only and holds the whole home (its things, its screen, its
scenes, the settings PIN, the phones); start the hub again with the same command. A real home offers no app to
bring things in from yet ([`docs/architecture/accounts.md`](docs/architecture/accounts.md)): to try
that step, add `--demo-app` for a made-up one whose things are simulated (and saved in that home).

**The app** ([below](#the-app)) shows the same first run the first time it starts, and keeps the
home in its own data folder. "Look around with a sample home first" shows a made-up home, kept on
the screen only, until "Set up my home".

## Screens it runs on

The panel needs a browser engine at least as new as **Chrome 111** (Android's WebView included),
**Safari 16.4** (every browser on iPadOS and iOS 16.4) or **Firefox 128**: its colors use
`oklch()` and `color-mix()`. The build targets exactly that (`build.target` in
`web/vite.config.ts`). An older screen does not show a broken panel: a small check that runs first
(`web/public/browser-check.js`) shows "This screen needs an update", in English and Spanish, and
says what to update.

On Android the app draws with the system's WebView, which is updated through the **Play Store**
("Android System WebView", and "Google Chrome" on Android 7 to 9), not with the tablet's system
updates. A wall tablet that has not been updated in years usually only needs those two updated.
A tablet without the Play Store can only get a newer WebView from its maker (its own app store or
a system update); if there is none, it cannot be the wall panel, and the page says so. In the app
the screen stays on while that page shows.
On an iPad or iPhone the engine comes with the system (Settings › General › Software Update).

## Development loop

No tablet or hardware needed: the hub can run a simulated home.

```sh
# Terminal 1: the hub with a simulated home on http://127.0.0.1:8080 (sign-in off)
cargo run -p vesta-hubd -- --dev

# Terminal 2: the wall panel UI
cd web
pnpm install
pnpm dev
```

Open the `http://localhost:5173/` URL Vite prints. The dev server proxies `/api` (HTTP and the
WebSocket) to the hub. If the hub runs on another port (`--port 9000`), start the UI with
`VESTA_HUB_ORIGIN=http://127.0.0.1:9000 pnpm dev`.

The simulated home has lights, a ceiling fan with a light, a blind, a garage door, a door strike,
a doorbell that rings every 3 minutes (to see the doorbell screen), two plugs that measure what
they draw (one of them only watched, so it has no switch), a robot vacuum (the **Plugs & Robot**
page) and a car charger with solar panels on a compressed day (12 minutes for 24 hours) whose own
power control keeps the home under its contracted power, and whose charging hours can be changed
from its settings (the **Energy** page). Like a real charger that does not report its hours, it
shows them as last read or saved, with where they came from and when ("Hours read from the
charger just now"), and reads them again when someone opens **Change hours**.

Press and hold a tile (or tap **Edit**) to arrange the screen: drag tiles to move them, tap one to
resize, rename or remove it, **Add** and **Pages** for new tiles and pages, **Done** to save. With
`--dev`, changes live in memory only (restarting the hub resets the simulated home); with
`--home DIR` they are saved in that folder. Hand-written files still work, for development and
tests: `vesta-hubd --config config.json --dashboard dashboard.json` saves changes back to them
(`config.example.json` and `dashboard.example.json` show the format).

The simulated home is set up, so `--dev` never shows the first run. To try it: `vesta-hubd --home`
on an empty folder (`--demo-app` for "Connect an app"), or `http://localhost:5173/?demo=1&first_run=1`
with no hub at all (in memory).

**Add → Add a scene** makes one button for several things at once ("Good night"): set the lights,
blinds and fans the way you want them, tick them, and the home saves how they are. Pressing the
button sets them once; it never keeps them that way afterwards, so a wall switch always wins
([`docs/architecture/scenes.md`](docs/architecture/scenes.md)). Scenes are saved to `scenes.json`
next to the dashboard file (in the `--home` folder or the app's data folder, with the home's other
files; in memory with `--dev`).

Devices keep what they must remember across restarts (for example a charger's last known
charging hours) in a `state` folder next to the config file, one JSON file per device, or
wherever `--state-dir <DIR>` says; `--dev` keeps it in memory. These files never hold secrets
(keys and passwords stay in `config.json`), and one that cannot be read is ignored.

The look is the "hearth" palette in `web/src/index.css`: warm neutral surfaces, one accent, and
one color per kind of thing (warm for lights, cool for fans, and so on) so a tile that is on
reads from across the room. Components only use those variables.

To look at the UI without a hub, open `http://localhost:5173/?demo=1` (a sample home with mock
state, mock phones and a mock app to connect). Add `&lang=es` to force Spanish.

### Setting up from the screen

Both live under the gear button (**Settings**) and are for admins; with `--dev` the panel is one.

**Connect an app** adds the things a household already uses with another app: sign in once on the
panel, choose what to add, and the hub adds it to the running home and saves it. `--dev` offers a
made-up **Demo app** (so does any hub started with `--demo-app`) that walks through every step: type any six characters or more (`000000` is
refused, to show the error), wait a few seconds at the code to scan (nothing has to scan it),
then choose from a list with one thing of every status. What it adds are simulated devices, kept
in memory like the rest of `--dev`; put them on a page with **Edit**, then **Add**. The first real
app (Smart Life / Tuya Smart) is written but not offered: it needs VESTA's own registration with
Tuya (`VESTA_TUYA_CLIENT_ID` and `VESTA_TUYA_SCHEMA` in the hub's environment, or in the build's
for the Android app, "Offering Smart Life / Tuya Smart" below), VESTA has none yet, and it has
never run against the real service. See
[`docs/architecture/accounts.md`](docs/architecture/accounts.md).

**Things in your home** lists every thing by room: rename it, move it to a room (or type a new
one, in any language) or remove it from the home; the hub saves the change to its config and
every screen shows it at once (see "What the household can change" in
[`docs/architecture/capabilities.md`](docs/architecture/capabilities.md)).

**Add a phone** shows a code for a phone to scan. With `--dev` alone the phones are simulated (a
restart forgets them, and the settings PIN): the code leads nowhere, so two routes that only
exist then play the phone's part while a code is on screen (`409 no_window` otherwise):

```sh
curl -X POST localhost:8080/api/v1/dev/phone-joined                       # "New phone" joins
curl -X POST localhost:8080/api/v1/dev/phone-joined -d '{"name":"Sam"}'   # with a name
curl -X POST localhost:8080/api/v1/dev/code-reused                        # "Someone else used this code"
```

With `--data-dir DIR` phones are added for real through `crates/vesta-link`, on the home network
only: the hub keeps its key, its phones, the hashed settings PIN and the port its link listens on
(so phones find it again after a restart) in DIR (readable by its owner only), and those two routes
are gone. It also announces itself on the home network with multicast DNS, under a name only its
phones can work out, so they find it when its address or port changes (`--home DIR` does the same,
with its folder, and so does the app). The phone's app joins by scanning the code ("The phone's
app", below); a small example can also join in a phone's place. It reads the link the code holds
from standard input (the link carries a secret, so keep it out of the shell history): `read_code`
reads it from a screenshot of the panel (PNG) or from what the hub gives its panel
(`GET /api/v1/pairing`), and writes it to standard output only:

```sh
cargo run -p vesta-hubd -- --dev --data-dir /tmp/vesta-dev      # real pairing, simulated devices
cargo run -p vesta-hub --example read_code -- code.png \
  | cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone
```

`--dev --data-dir` is real pairing with sign-in off, so `vesta-hubd` marks such a folder
`DEVELOPMENT-ONLY` and a hub with sign-in on refuses to use it; `--dev` in turn refuses a folder a
real home uses. A forgotten settings PIN is cleared from the hub's own storage, never from the panel:
stop the hub, run `vesta-hubd clear-settings-pin --data-dir DIR` (with `--home DIR`, the same
folder), start it and choose a new one on
the panel (every admin is told). Deleting the file is not enough: a home with phones of people who
live here and no PIN file keeps the PIN locked.

Phones are told the name the home has now (the config's `home_name`; with `--home`, the name
chosen on the panel), also when it was named or renamed after the hub started; phones added before
learn a new name when they next connect. `--home-name NAME` is only for a home with no name yet
(default "Home"). What is built, what is not and where the code differs from the design:
[`docs/architecture/pairing.md`](docs/architecture/pairing.md).

#### A phone on a computer

The same example plays the rest of a phone: the homes it was added to and the local proxy its
app's WebView talks to. The proxy serves the UI itself (a built `web/dist`) on `127.0.0.1` and
forwards only `/api` to the active home over the encrypted link:

```sh
cargo run -p vesta-link --features client --example phone -- homes /tmp/vesta-phone      # * marks the active one
cargo run -p vesta-link --features client --example phone -- use /tmp/vesta-phone 2      # switch homes
cargo run -p vesta-link --features client --example phone -- run /tmp/vesta-phone --ui web/dist [--port 9100]
# the same, and look the home up on the home network when nobody answers where it was
cargo run -p vesta-link --features client,mdns --example phone -- run /tmp/vesta-phone --ui web/dist
```

`run` prints a one-time sign-in URL (valid once, for 60 s; press Enter for another). Open it in a
browser on the same computer, or use it with `curl`:

```sh
curl -c jar -b jar "<the URL>"                                          # 303, the cookie lands in ./jar
curl -b jar -H "Origin: http://127.0.0.1:9100" http://127.0.0.1:9100/api/v1/health
```

With a hub started with `--data-dir` (as above) this is the home's real panel, through the
encrypted link. To try the phone's side without a hub, `home_double` is a stand-in home (echo and
WebSocket routes, the one the proxy tests use); it prints its pairing link on standard output:

```sh
cargo run -p vesta-link --all-features --example home_double -- --bind 127.0.0.1:9101 > link.txt
cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone < link.txt
```

Without `--dev` the hub needs a sign-in: it logs a one-time URL at start-up (single use, valid
for 60 s) to open in a browser on the same machine. Add `--ui web/dist` (after `pnpm build`) to
serve the panel from the hub itself, or `--allow-origin http://localhost:5173` to use the Vite
dev UI (open the same `/api/v1/session?code=…` path on `http://localhost:5173`). See
[`docs/architecture/local-session.md`](docs/architecture/local-session.md).

### The app

`apps/tauri` is the Tauri v2 app. With `--features hub` it runs the hub in-process and shows the
wall panel in a native window. The home lives in the app data folder (e.g. `~/Library/Application
Support/org.usevesta.app/` on macOS), laid out like `vesta-hubd --home`: with nothing there it is a
new home and the panel shows the first run; delete the folder's `config.json`, `dashboard.json`,
`settings-pin.json` and `state/` to start over (and the link's files below, to forget the phones).

**The app's identifier is `org.usevesta.app`** everywhere: Android's application id, Apple's bundle
id, the data folders and keychain items named after it. Whatever else is named after the app goes
under `org.usevesta`: the plugins' Android namespaces and Kotlin packages are `org.usevesta.panel`
and `org.usevesta.phone` (their JNI names follow), their components, actions and queues take those
prefixes, and the macOS and iOS keychain service is `org.usevesta.app.home-key`. Until 2026-12-01 it
was `com.usevesta.app`, which names a domain the project does not hold; nothing had been published,
so nothing is migrated, and `apps/tauri/src-tauri/tests/app_identifier.rs` fails if that name comes
back outside this sentence. To every system, a test build installed under the old identifier is
another app: it stays installed next to the new one, and its home, its sealed keys and the phones
added to it do not carry over. Remove it to start clean: on Android, `adb uninstall` with the old
identifier (its data folder under `/data/user/0/` and its Keystore keys go with it; a wall tablet
must lose it, or its home service keeps starting with the tablet); on macOS, quit it and delete its
folder in `~/Library/Application Support/` and its `home-key` items in the login keychain; on iOS
and iPadOS, delete the app (its container goes; the new app cannot read the old one's Keychain
items). Phones added to a test home under the old identifier are added again from the new home's
panel.

Phones are added from the panel ("Add a phone") as with `vesta-hubd --home`: the app runs the
home's link to its phones from the same folder (its key, `clients.json`, `link.json`,
`lookup.key`) and announces the home on the home network. If the link cannot start, the home runs
anyway, the panel says phones cannot be added right now and the log says why. On macOS 15 and
later the first start asks Local Network permission ("VESTA uses your home network so your home
and the phones added to it can reach each other."); without it, phones on other devices cannot
reach the home. `kill` and Ctrl-C stop the desktop app cleanly, as closing its window does.

To try the app without touching the home of an installed copy, a debug build takes the folder of
a home to run from `VESTA_DEV_HOME` (release builds ignore it): it keeps nothing in the window's
web storage and logs a one-time sign-in link, so the same panel can be opened in a browser on
this machine too.

```sh
open -n --env VESTA_DEV_HOME=/tmp/vesta-app-home --stderr /tmp/vesta-app.log \
  target/debug/bundle/macos/VESTA.app
```

```sh
cd web && pnpm install && cd ../apps/tauri && pnpm install

# Hot reload: Vite on http://localhost:1420, the in-process hub on 127.0.0.1:8181,
# so it can run next to the browser loop above.
pnpm tauri dev --features hub

# A debug build of the macOS app (target/debug/bundle/macos/VESTA.app)
pnpm tauri build --features hub --debug --bundles app
```

iOS/iPadOS never get the `hub` feature (iPhones and iPads are always clients): see "iOS and iPadOS"
below.

### The phone's app

Built **without** `--features hub`, the same app is the phone's: no home inside, only the homes
this device was added to. It starts `vesta-link`'s local proxy on `127.0.0.1` (the UI embedded in
the app, `/api` forwarded to the home over the encrypted link), signs its window in with a one-time
code, and shows "Scan the code on your wall panel" until it belongs to a home. Then the home's own
panel, with a button in the header for which home is on screen (switch, "Add another home",
"Remove this home"). A member's or a guest's phone does not offer arranging the screens or the
home's settings. What is built and what is not:
[`docs/architecture/pairing.md`](docs/architecture/pairing.md), "The phone's app".

On a computer (development: a computer has no camera, so a **debug** build takes the link from the
terminal it was started from; `read_code`, above, turns a screenshot of the code into the link):

```sh
cd apps/tauri
# The home: the app with the hub, on a scratch folder (both builds write
# target/debug/vesta-app, so keep a copy of this one), or `vesta-hubd --home`
pnpm tauri build --features hub --debug --bundles app
cp -R ../../target/debug/bundle/macos/VESTA.app /tmp/VESTA-home.app
VESTA_DEV_HOME=/tmp/vesta-app-home /tmp/VESTA-home.app/Contents/MacOS/vesta-app &
# The phone, built without the hub
pnpm tauri build --debug --bundles app
# On the home's panel: Settings → Phones → Add a phone; screenshot the code
# (code.png), and hand its link straight to the phone
cargo run -p vesta-hub --example read_code -- code.png | ../../target/debug/vesta-app
```

On macOS the app keeps its key for each home in the login keychain. A rebuilt debug app is a new
program to macOS, so the first time it reads a key an earlier build saved, macOS asks for the
login password ("Always Allow" ends it for that build). `VESTA_DEV_FILE_KEYS=1` makes a debug build
keep its keys in `0600` files instead (development only). Its homes are in
`~/Library/Application Support/org.usevesta.app/phone/`; delete that folder (and the keychain
items named `org.usevesta.app.home-key`) to start over.

On Android (same prerequisites as the tablet, below):

```sh
cd apps/tauri
pnpm tauri android build --debug --target aarch64 --apk      # without --features hub
adb install -r src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
adb shell am start -n org.usevesta.app/.MainActivity
# The link from the code, as the phone's camera app would hand it over (keep the quotes: `#`)
adb shell "am start -a android.intent.action.VIEW -d 'https://pair.usevesta.org/p#…' org.usevesta.app"
```

The app reads the code with the camera, after asking for it in plain words (and showing the way to
the phone's settings after a "no"). On Android two scanners can read it, behind the same screen:
Google's (ML Kit, through Play services) only when it can read right now, and the app's own
(CameraX and ZXing, nothing of Google's) in every other case: no Play services, Google's part not
downloaded yet, no internet, or Google's scanner not starting. Nobody waits for a download
([`pairing.md`, "Reading the code"](docs/architecture/pairing.md#reading-the-code), with the
reader's measured limits). iOS reads with Apple's scanner.

**Trying the app's own scanner on a phone.** A debug build has a switch that makes the app's own
scanner read whatever the phone has (it never asks Play services then). With the phone in
developer mode and USB debugging on:

```sh
cd apps/tauri
pnpm tauri android build --debug --target aarch64 --apk      # the phone's app: without --features hub
adb install -r src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
adb shell setprop debug.vesta.scanner own      # until the phone restarts
adb shell am start -n org.usevesta.app/.MainActivity
adb logcat -s RustStdoutStderr:V VestaPhone:V  # "debug.vesta.scanner = own: the app's own scanner reads"
adb shell setprop debug.vesta.scanner ''       # back to the rule: Google's when it can read right now
```

Then open "Add a phone" on the wall panel and scan, and try what the tests can only model: from
arm's length and from about a metre; straight on, then 30 to 45° from the side and from below; the
panel's screen dim, then bright, with a lamp or a window reflected in it; the panel in its dark
theme with the room dark. Without the switch, the log says what the phone answered about Google's
scanner (`the system's scanner state=Ready` reads with Google's; any other state with the app's own).

**Opening the app from the phone's own camera** needs the pairing domain (`pair.usevesta.org`, the
project's) to vouch for the app; nothing of VESTA's is served there yet, so the link opens in the browser, and
scanning inside the app is the way in. For Android, `https://pair.usevesta.org/.well-known/assetlinks.json`
must list `org.usevesta.app` with the SHA-256 fingerprint of the certificate the app is signed with
(a release key; debug keys differ per machine); the app already asks Android to verify it
(`autoVerify`, so installing it makes Android ask that host for the file). For iOS,
`https://pair.usevesta.org/.well-known/apple-app-site-association` with the app's Team ID and bundle
id, and the Associated Domains entitlement `applinks:pair.usevesta.org`. The app reads links on no
other host ([`docs/architecture/pairing.md`](docs/architecture/pairing.md), "QR payload").

### Android (the wall tablet)

Needs Android Studio's SDK and NDK, a JDK 17 and the Rust Android targets
([Tauri prerequisites](https://v2.tauri.app/start/prerequisites/#android)):

```sh
export ANDROID_HOME="$HOME/Library/Android/sdk"          # macOS default
export NDK_HOME="$ANDROID_HOME/ndk/<version>"
export JAVA_HOME="<a JDK 17>"
rustup target add aarch64-linux-android
```

The dev loop is build, install, read the logs. Debug APKs are signed with the local Android debug
key (`~/.android/debug.keystore`, never in this repo).

```sh
cd apps/tauri
# Debug APK with the hub in-process, for 64-bit ARM tablets and emulators
pnpm tauri android build --debug --target aarch64 --apk --features hub
adb install -r src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
adb shell am start -n org.usevesta.app/.MainActivity
# Rust logs (the hub too), Tauri and the page's console
adb logcat -s RustStdoutStderr:V Tauri/Console:V
```

The home lives in the app's private folder (`/data/user/0/org.usevesta.app/`, reachable with
`adb shell run-as org.usevesta.app` on debug builds); a fresh install shows the first run. Phones
reach the tablet's home through the link, also with the screen off (how the emulator's link can
be reached from the computer: [`docs/architecture/android-hub.md`](docs/architecture/android-hub.md),
"Phones"). Debug builds can be inspected from desktop Chrome at
`chrome://inspect`. A release APK (`pnpm tauri android build --target aarch64 --apk --features
hub`) comes out unsigned; signing for distribution is not set up yet.

`pnpm tauri android dev` does not work with the hub in-process: Tauri's mobile dev mode loads the
dev server through its own proxy (dropping the sign-in link), and the dev server on the computer
would send `/api` to the computer, not to the tablet. The app stops with an error saying so. The
UI is the same on every target, so do UI work with the browser or desktop loops above and use
the APK for Android itself.

Android pieces:

- `apps/tauri/src-tauri/gen/android`: the Android Studio project exactly as
  `pnpm tauri android init` generated it, plus the launcher icons from `pnpm tauri icon
  src-tauri/icons/icon.svg`. Committed (Tauri's own template ignores only `gen/schemas`), but
  never edited by hand for VESTA behaviour: regenerate it with the CLI after a Tauri upgrade.
- `apps/tauri/plugins/panel` (`tauri-plugin-vesta-panel`): VESTA's native Android code, an
  Android library merged into the app. Its network security config allows plain HTTP only to
  `127.0.0.1` and `localhost` (the panel's own origin), in debug and release; it keeps the
  screen on while the panel is in the foreground, runs the foreground service that runs the
  home and keeps it running (it starts the home through the app library's second entry point,
  `apps/tauri/src-tauri/src/entry.rs`, when the tablet has started and after a crash), and holds
  "Open VESTA when this tablet starts" (below).

#### Setting up a tablet as the wall panel

What the tablet needs, and what happens on it
([`docs/architecture/android-hub.md`](docs/architecture/android-hub.md) has the details and what
was measured):

- **Mains power** and **no screen lock** (with one, Android starts the home only after the first
  unlock: its folder is encrypted until then).
- Once the home is set up (right after the first run), the panel asks two things, once, through
  Android's own dialogs: **notifications**
  (so the tablet can show that the home is running, and say if it stops) and **running with the
  screen off** (Android's battery exemption; some makers' battery savers stop apps without it).
  Both can be changed later in Settings, This screen. The home runs either way while the screen
  is on (during the first run too; on Android 13+ its notice only shows once notifications are
  allowed).
- **The notice**: while the home runs, a quiet notification says "Your home is running on this
  screen" (no sound). It is the sign that Android keeps the home going with the screen off and
  the app in the background. Android 13+ also lists VESTA under "Active apps" in quick
  settings; stopping it there stops the home until VESTA is opened again or the tablet restarts
  (on purpose: the next restart brings it back; `docs/architecture/android-hub.md`).
- **After a power cut, a crash or an update**, the home comes back by itself, with nothing
  opened: once it has run on the tablet, VESTA starts it when the tablet has started and when a
  new version is installed, and Android starts it again after the app's process died. Phones reach it as before. If it cannot start, the notice says
  "Your home stopped on this screen. Tap to start it again."
- **The panel on screen after a power cut**: turn on **"Open VESTA when this tablet starts"**
  (Settings, This screen; off by default). VESTA becomes the tablet's Home screen through
  Android's own dialog: the panel comes back by itself after the tablet starts, and after
  Android closes it, and the tablet's Home button shows the panel. Turning it off gives the
  tablet its own Home screen back; the home keeps running either way.

A full kiosk (the tablet locked to VESTA, updates without asking) needs Device Owner and comes
later (see the roadmap).

To watch the service with `adb`: `adb shell dumpsys activity services org.usevesta.app`
(`HomeService`, `isForeground=true`), `adb shell dumpsys notification --noredact` (the notice),
`adb shell dumpsys power | grep vesta` (the wake lock). The hub's port is in
`adb shell run-as org.usevesta.app cat /data/user/0/org.usevesta.app/panel-port`. Who started
the home is in the log (`adb logcat -s RustStdoutStderr:V VestaHome:V`: "started by the home's
service", or "by the panel"), also when the service started it before any panel opened.

The app keeps the screen on from the moment its window exists (the first run and "This screen
needs an update" included), and keeps the panel clear of the status bar, the navigation bar or
taskbar and the keyboard: Android's WebView does not report them to the page by itself
([`docs/architecture/android-hub.md`](docs/architecture/android-hub.md), "Safe areas").

#### Offering Smart Life / Tuya Smart (whoever distributes the app)

"Connect an app" can offer the Smart Life / Tuya Smart sign-in only with a **registration** of
the project with Tuya (a client ID and a "schema"), which belongs to whoever builds and
distributes the app, never to a household. `vesta-hubd` reads it from its environment when it
runs; the app has no environment of its own, so it takes the same two names **when it is
compiled**:

```sh
cd apps/tauri
VESTA_TUYA_CLIENT_ID=<your client id> VESTA_TUYA_SCHEMA=<your schema> \
  pnpm tauri android build --target aarch64 --apk --features hub
```

- Without them the app is built exactly as before and does not offer it. If they are set when a
  hub runs, those win over the ones it was built with (`vesta_drivers::tuya_registration`).
  Cargo rebuilds when they change.
- **They end up inside the APK in plain text**: `strings` on `lib/arm64-v8a/libvesta_app_lib.so`
  shows them, so anyone who has the APK can read them. That is acceptable: a registration
  identifies the project to Tuya's sign-in, it is not a password (there is no secret in it), and
  Tuya's QR sign-in is made for apps installed on people's own devices, where it cannot be
  hidden. With it, someone could make another app present itself to that sign-in as this
  project, or use up its allowance, and Tuya could then withdraw the registration, which would
  stop the sign-in in every copy of the app. It gives no access to anyone's account or devices:
  each sign-in still needs that household to scan the code in its own Smart Life app and agree.
- **Never commit one**, of any project: not in code, tests, docs, CI or build scripts. CI and
  this repository build without one.
- **Not tried against the real service**: VESTA has no registration yet. What was checked is that
  an APK built with made-up values offers "Connect Smart Life" (not tapped) and one built without
  offers nothing.

### iOS and iPadOS (a phone, or an iPad on the wall)

iPhones and iPads are always clients of a home: the app is built **without** `hub` (a build with it
stops with an error saying so), and nothing that runs the home, `go2rtc` included, is in it. An iOS
build is the phone's app above: "Scan the code on your wall panel" until it belongs to a home, then
that home's panel through the encrypted link.

Building needs Xcode with an iOS simulator and the Rust iOS targets, nothing else: the Xcode project
is in the repository.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
```

A **release** build with Xcode 27 also wants `rustup component add llvm-tools`: without its
`llvm-objcopy`, `swift-rs` warns that the Swift plugins' entry points "stay internalized" (not tried
on a release build yet; debug builds do not need it).

**Build it with `apps/tauri/scripts/ios-build.sh`**, which runs `pnpm tauri ios build` with the same
arguments and two safeguards, both because of how Tauri's CLI (2.12.6) builds for iOS:

- A device build needs the developer team, from `APPLE_DEVELOPMENT_TEAM` (never from a file: this is a
  public repository), and Tauri writes it into `gen/apple/vesta-app.xcodeproj/project.pbxproj` while
  building. The script puts that file back when the build ends, however it ends, and refuses to start
  if the file already has changes of its own (it never throws away anyone's edits). `cargo test` fails
  if a team, a provisioning profile, someone's certificate or a path in someone's home folder reaches
  the Tauri config or a file of the iOS project that git would commit
  (`apps/tauri/src-tauri/tests/no_signing_team.rs`).
- Tauri passes `-allowProvisioningUpdates` to every `xcodebuild` it runs, simulator builds included,
  which lets Xcode create or renew profiles, identifiers and devices in the Apple account signed in to
  Xcode. The script drops it: the app is signed only with what the Mac already has, and the build fails
  when that is not enough. To let Xcode fix that in your own account, run
  `pnpm tauri ios build` yourself, then `git restore` the project file.

`pnpm tauri ios dev` does not work for the phone's app (as on Android: the page must come from the
app's own proxy), so build it, install it and run it. In a **simulator**, from `apps/tauri`:

```sh
./scripts/ios-build.sh --debug --target aarch64-sim
xcrun simctl install <simulator> src-tauri/gen/apple/build/arm64-sim/VESTA.app
SIMCTL_CHILD_VESTA_DEV_LINKS=1 xcrun simctl launch <simulator> org.usevesta.app
# Its log (Tauri sends the app's output to the system log)
xcrun simctl spawn <simulator> log show --last 5m --predicate 'subsystem == "org.usevesta.app"'
```

A simulator has no camera, so the scan screen says so, and a **debug** build started with
`VESTA_DEV_LINKS=1` takes the link from a file in its own temporary folder instead, reads it once and
deletes it (release builds do not have this; the link never reaches the page or the log). With the
code on the home's panel (Settings → Phones → Add a phone):

```sh
C=$(xcrun simctl get_app_container <simulator> org.usevesta.app data)
cargo run -p vesta-hub --example read_code -- code.png > "$C/tmp/.vesta-dev-link.part" \
  && mv "$C/tmp/.vesta-dev-link.part" "$C/tmp/vesta-dev-link"
```

The app keeps its key for each home in the **Keychain**, this device only
(`WhenUnlockedThisDeviceOnly`: never in a backup, never on another phone), and its homes in
`Library/Application Support/org.usevesta.app/phone/` in the app's container. iOS gives the Keychain
only to an app with an application identifier. A device build always has one; Xcode gives a
simulator build one too when the Mac has a signing identity. A simulator build without one keeps its
keys in `0600` files in its container instead and says so in its log.

For a **device** (an iPhone or iPad with Developer Mode on, paired with this Mac), from `apps/tauri`:

```sh
APPLE_DEVELOPMENT_TEAM=<your team id> ./scripts/ios-build.sh --debug
xcrun devicectl device install app --device <the iPhone> \
  src-tauri/gen/apple/build/vesta-app_iOS.xcarchive/Products/Applications/VESTA.app
```

The build writes `src-tauri/gen/apple/build/arm64/VESTA.ipa` and the signed app in the archive above
(about 150 MB with debug information). The app asks for no capability of its own: its signature has
the application identifier `<prefix>.org.usevesta.app`, the team and `get-task-allow`, which is what
every development build has, and the Keychain group iOS gives it is that same identifier. So signing
needs an Apple Development identity and a development profile that covers `org.usevesta.app` and the
device on the Mac. A wildcard team profile that Xcode already manages is enough; with the script, no
Apple account is touched. No multicast entitlement and no associated domains yet (below).

**The Xcode project** (`apps/tauri/src-tauri/gen/apple`) is Tauri CLI output, committed like the
Android one and never edited by hand. What must differ from Tauri's defaults lives where the CLI
reads it:

- `src-tauri/ios-project.yml`: Tauri's own XcodeGen template (tauri-cli 2.12.6) plus two additions:
  `src-tauri/ios/<language>.lproj` at the top of the app, and the system libraries the link to the home
  calls into (`SystemConfiguration.framework`, `libresolv.tbd`: a Rust static library does not tell
  Xcode what to link). `bundle.iOS.template` names it as `src-tauri/ios-project.yml`, because Tauri reads
  that path from the folder `pnpm tauri ios init` runs in (`apps/tauri`), not from `src-tauri`.
- `src-tauri/Info.ios.plist`: merged into the project's `vesta-app_iOS/Info.plist` on every build,
  after `Info.plist` (the Mac's sentence there is not the phone's), and committed merged. It holds the
  sentences iOS shows under its own questions, in English; `src-tauri/ios/es.lproj/InfoPlist.strings`
  has them in Spanish:
  - **Local Network** ("VESTA uses your home network to connect to your home."): asked the first time
    the app reaches the home network, which is when it adds itself to a home (it dials the addresses in
    the code). Without it the phone cannot reach the home at all, not even at home.
  - **Camera** ("VESTA uses the camera to scan the code shown on the wall panel."): asked when "Scan
    the code" is first tapped; the scan screen says why just before.
- `bundle.iOS.minimumSystemVersion` is 16.4: the panel needs Safari 16.4's WebKit, and the app uses the
  system's.
- The app icon, from `pnpm tauri icon src-tauri/icons/icon.svg --ios-color '#3a3d42'`: iOS icons have
  no transparency, so the margin takes the icon's own colour. That command also rewrites the desktop
  and Android icons; keep only what it changes in `gen/apple`.

**Regenerating the project** (after a Tauri upgrade, with the template copied again and the additions
put back, or after changing anything above) needs [XcodeGen](https://github.com/yonaskolb/XcodeGen),
which Tauri's CLI runs to write it: `brew install xcodegen`. Only that. `pnpm tauri ios init` also
wants CocoaPods and libimobiledevice, and installs whichever is missing itself (with Homebrew, or
`sudo gem install cocoapods`), but this project has no pods and installs on devices with Xcode's own
`devicectl`. The CLI only checks that a `pod` and an `idevicesyslog` command exist, so two stand-ins
on `PATH` for that one command keep it from installing anything. From `apps/tauri`:

```sh
rm -rf src-tauri/gen/apple/build src-tauri/gen/apple/Externals  # build output; init would add it to the project
stand_ins=$(mktemp -d)
printf '#!/bin/sh\nexit 1\n' > "$stand_ins/pod" && cp "$stand_ins/pod" "$stand_ins/idevicesyslog"
chmod +x "$stand_ins/pod" "$stand_ins/idevicesyslog"
env -u APPLE_DEVELOPMENT_TEAM PATH="$stand_ins:$PATH" pnpm tauri ios init --ci --skip-targets-install
./scripts/ios-build.sh --debug --target aarch64-sim  # merges Info.ios.plist into the project
```

Commit `gen/apple` as that build leaves it. `init` keeps files that already exist (the icons) and
rewrites the rest. Without `--skip-targets-install` it also adds the Intel simulator's Rust target;
with `APPLE_DEVELOPMENT_TEAM` set, the team would land in the project (the test above fails then).

Cargo alone also builds the app's library and VESTA's Swift code for iOS, which is what the checks
below do. The phone's side of the link (`vesta-link`, feature `client`) can also be tried inside a
simulator on its own, which shares this Mac's network: `phone_check` joins a home with its pairing
link (read from standard input, never printed), starts the local proxy, signs in to it and reads the
home's devices through it:

```sh
cargo build -p vesta-link --features client --example phone_check --target aarch64-apple-ios-sim
xcrun simctl spawn <simulator> target/aarch64-apple-ios-sim/debug/examples/phone_check /tmp/vesta-check < link.txt
```

iOS pieces:

- `apps/tauri/plugins/panel/ios` (Swift, in `tauri-plugin-vesta-panel`): keeps the screen on while a
  wall panel's page asks (the idle timer; iOS only honours it in the foreground). The phone's page is
  never given that command, so a phone's screen times out as usual. The safe area needs no native code
  on iOS: with the page's `viewport-fit=cover`, the WebView fills the screen and reports the status
  bar, the Dynamic Island and the home indicator in `env(safe-area-inset-*)` by itself (measured on an
  iPhone 17 simulator in portrait: 62 px at the top, 34 px at the bottom, the page 402 × 874).
- The page is served by the app's proxy on `http://127.0.0.1:<port>`, which WKWebView loads without
  any App Transport Security exception (a numeric loopback address).

On an iPhone, a debug build (signed by hand, before the project was generated) has joined a home on a
Mac by scanning the code on its screen in the app (Apple's reader, through Tauri's scanner plugin),
after the camera and Local Network questions, and was used there.

Not on iOS yet, and what each needs:

- **Finding the home again after its address changes.** It needs multicast on the home network, which
  iOS only allows with Apple's multicast entitlement (`com.apple.developer.networking.multicast`):
  requested from Apple for the app, then carried by a profile for the app's own identifier (a wildcard
  profile cannot carry it). Then a Swift lookup through Bonjour
  ([`docs/architecture/pairing.md`](docs/architecture/pairing.md)). `vesta-link`'s `mdns` feature
  builds for iOS but stays off there. A home that comes back on the same address is found again
  (checked).
- **Opening the app from the system camera.** Scanning the code with the Camera app needs the pairing
  domain (`pair.usevesta.org`) to vouch for the app (Universal Links): an `apple-app-site-association`
  file there with the team and bundle id, and the Associated Domains entitlement
  (`applinks:pair.usevesta.org`), which also needs a profile for the app's own identifier. Until then
  the Camera app opens the link in Safari, and only scanning in the app reads it.
- **Landscape** is not verified: Xcode 27's simulator cannot be turned from the command line, and it
  has not been looked at on a phone.
- **The homes' file is in a backup.** `homes.json` (with each home's lookup secret) sits in
  `Application Support`, which iOS backs up; the keys do not, so a phone restored from a backup is asked
  to be added again. The folder should be excluded from backups, as Android does.
- **The plain-words Local Network explanation** before the first scan is not built: iOS asks when the
  app first reaches the home network, which joining does, and someone who says no is not shown how to
  turn it back on yet.
- **An iPad on the wall as a client** keeps the screen on only if its page is a wall panel's; the
  phone's app (every iOS build today) is not, so its screen times out. Brightness and Guided Access are
  not built either: the screensaver cannot dim the screen (`UIScreen.brightness` is next), and kiosk
  mode reports nothing (an app cannot lock an iPad itself; it can tell whether Guided Access is on).
- **Release and distribution builds** (TestFlight, the App Store) are not set up.

## Devices

Each kind of device has its own driver crate in `crates/drivers/`, enabled by a Cargo feature of
`vesta-drivers` (the only place that maps a `driver` key in `config.json` to a crate):

| `driver` | Devices | Notes |
|---|---|---|
| `sim` | the simulated home | `vesta-hubd --dev`, demos and tests |
| `v2c` | V2C Trydan EV chargers (local HTTP API) | charger plus grid, house, solar and battery readings; never touches the charger's contracted-power settings. Optional `cloud_api_key`: see and change the charging hours from the panel (stored in the charger through V2C's cloud when saved; read from it when someone opens the hours editor, at most every 30 s, never on a timer). See [`crates/drivers/vesta-driver-v2c/README.md`](crates/drivers/vesta-driver-v2c/README.md) |
| `tuya` | Tuya / Smart Life plugs, switches and robot vacuums (local protocol 3.3, 3.4, 3.5) | found on the network by their own broadcasts; each needs its local key. See [`crates/drivers/vesta-driver-tuya/README.md`](crates/drivers/vesta-driver-tuya/README.md) |

`config.example.json` shows one of each (with placeholder addresses and keys). Real `config.json`
files stay out of git.

Tuya devices are added with the hub itself, from the device list tinytuya's wizard writes (so
nobody edits JSON by hand):

```sh
cargo run -p vesta-hubd -- tuya-import devices.json --out config.json            # add or update them
cargo run -p vesta-hubd -- tuya-import devices.json --out config.json --read-only # watch only: never sends a command
```

It listens for the devices' broadcasts for a few seconds to learn their address and protocol, and
writes `config.json` readable by its owner only: **it holds each device's local key**, which
controls the device. Keep it out of git, chats and screenshots.

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features

cd web
pnpm typecheck && pnpm lint && pnpm test && pnpm build
pnpm test:e2e   # end-to-end tests (live control, the car charger, editing the screen, adding a phone) against a real vesta-hubd --dev, and the first run against vesta-hubd --home on an empty folder

cd ../apps/tauri
pnpm tauri build --features hub --debug --bundles app   # the app still builds

# The Android build of the app (needs the Android setup above)
cargo clippy -p vesta-app --target aarch64-linux-android --features hub -- -D warnings

# The iOS build of the app and the phone's side of the link (needs Xcode and the iOS targets)
cargo clippy -p vesta-app --target aarch64-apple-ios-sim -- -D warnings
cargo clippy -p vesta-link --features client --examples --target aarch64-apple-ios -- -D warnings
./scripts/ios-build.sh --debug --target aarch64-sim   # the iOS app builds through its Xcode project
```

`cargo test` also regenerates the TypeScript bindings in `web/src/api/generated/` (the app's
kiosk command types in its `shell/` folder). The workspace includes the Tauri app, so building
it on Linux needs the WebKitGTK development packages
([Tauri prerequisites](https://v2.tauri.app/start/prerequisites/)).

`pnpm test:e2e` starts its own `vesta-hubd --dev` with `cargo run` on a free port and stops it
afterwards (the first run's test starts `--home` on an empty temporary folder and signs in like the
panel). To use a `--dev` hub that is already running instead:
`VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e` (the first run's test still starts its own).

## License

Apache-2.0. See [`LICENSE`](LICENSE).
