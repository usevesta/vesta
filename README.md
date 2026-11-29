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
- **Set up from the screen, never from files**: "Connect an app" brings in the things a household
  already uses with another app, "Things in your home" renames them, moves them to a room or
  removes them, "Add a phone" pairs a phone by scanning a code, and holding a tile rearranges
  the screen. The first two are early: see
  [Setting up from the screen](#setting-up-from-the-screen).
- **If VESTA fails, the home keeps working** like a normal home.

Architecture notes and the roadmap live in [`docs/`](docs/); contributor rules are in
[`AGENTS.md`](AGENTS.md).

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
`vesta-hubd --config config.json --dashboard dashboard.json` they are saved back to that file.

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
made-up **Demo app** that walks through every step: type any six characters or more (`000000` is
refused, to show the error), wait a few seconds at the code to scan (nothing has to scan it),
then choose from a list with one thing of every status. What it adds are simulated devices, kept
in memory like the rest of `--dev`; put them on a page with **Edit**, then **Add**. The first real
app (Smart Life / Tuya Smart) is written but not offered: it needs VESTA's own registration with
Tuya (`VESTA_TUYA_CLIENT_ID` and `VESTA_TUYA_SCHEMA` in the hub's environment, and a hub started
with `--config`), VESTA has none yet, and it has never run against the real service. See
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
phones can work out, so they find it when its address or port changes. No app scans the code yet, so a small example joins in a
phone's place. It reads the link the code holds from standard input (read the code with any QR
reader; the link carries a secret, so keep it out of the shell history):

```sh
cargo run -p vesta-hubd -- --dev --data-dir /tmp/vesta-dev      # real pairing, simulated devices
cargo run -p vesta-link --features client --example phone -- join /tmp/vesta-phone
```

`--dev --data-dir` is real pairing with sign-in off, so `vesta-hubd` marks such a folder
`DEVELOPMENT-ONLY` and a hub with sign-in on refuses to use it; `--dev` in turn refuses a folder a
real home uses. A forgotten settings PIN is cleared from the hub's own storage, never from the panel:
stop the hub, run `vesta-hubd clear-settings-pin --data-dir DIR`, start it and choose a new one on
the panel (every admin is told). Deleting the file is not enough: a home with phones of people who
live here and no PIN file keeps the PIN locked.

`--home-name NAME` sets what phones call the home (default "Home"). What is built, what is not
and where the code differs from the design:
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
wall panel in a native window. Without a home set up (`config.json` + `dashboard.json` in the
app data folder, e.g. `~/Library/Application Support/com.usevesta.app/` on macOS) it runs the
simulated home. With a home set up, devices keep their state in `state/` in that same folder.

```sh
cd web && pnpm install && cd ../apps/tauri && pnpm install

# Hot reload: Vite on http://localhost:1420, the in-process hub on 127.0.0.1:8181,
# so it can run next to the browser loop above.
pnpm tauri dev --features hub

# A debug build of the macOS app (target/debug/bundle/macos/VESTA.app)
pnpm tauri build --features hub --debug --bundles app
```

iOS/iPadOS never get the `hub` feature (iPhones and iPads are always clients); the iOS app is
not built yet.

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
adb shell am start -n com.usevesta.app/.MainActivity
# Rust logs (the hub too), Tauri and the page's console
adb logcat -s RustStdoutStderr:V Tauri/Console:V
```

Without `config.json` + `dashboard.json` in the app's private folder
(`/data/user/0/com.usevesta.app/`, reachable with `adb shell run-as com.usevesta.app` on debug
builds) it runs the simulated home. Debug builds can be inspected from desktop Chrome at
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
  `127.0.0.1` and `localhost` (the panel's own origin), in debug and release; it also keeps the
  screen on while the panel is in the foreground.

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
pnpm test:e2e   # end-to-end tests (live control, the car charger, editing the screen, adding a phone) against a real vesta-hubd --dev

cd ../apps/tauri
pnpm tauri build --features hub --debug --bundles app   # the app still builds

# The Android build of the app (needs the Android setup above)
cargo clippy -p vesta-app --target aarch64-linux-android --features hub -- -D warnings
```

`cargo test` also regenerates the TypeScript bindings in `web/src/api/generated/` (the app's
kiosk command types in its `shell/` folder). The workspace includes the Tauri app, so building
it on Linux needs the WebKitGTK development packages
([Tauri prerequisites](https://v2.tauri.app/start/prerequisites/)).

`pnpm test:e2e` starts its own `vesta-hubd --dev` with `cargo run` on a free port and stops it
afterwards. To use a hub that is already running instead:
`VESTA_HUB_URL=http://127.0.0.1:8080 pnpm test:e2e`.

## License

Apache-2.0. See [`LICENSE`](LICENSE).
