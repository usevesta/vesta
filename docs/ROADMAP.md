# VESTA Roadmap

Status: **pre-alpha, design phase.** Nothing here is a promise; it is the current plan.

## Phases

### v1 — One home, local only
Goal: a real home controlled from a wall tablet and phones on the same network.
- Hub on an Android wall tablet (`hub` feature). `vesta-hubd` on macOS/Linux is the development loop from day one. Status: the hub runs in the app, one per process, started by the panel or by its foreground service, which keeps it running with the screen off, in Doze and in the background, and starts it with nothing opened when the tablet has started, after an update of the app and after the app's process died (a crash, Android killing it); the panel opened later attaches to it. "Open VESTA when this tablet starts" (opt-in) also puts the panel back on screen. Checked on an Android 15 emulator, not yet on a real tablet. Phones reach the tablet's home through the link in each of those cases, also with the screen off and in Doze (checked on the emulator through its console's UDP redirect; `docs/architecture/android-hub.md`).
- Tuya local driver: lights, switches, blinds, garage door, fans.
- Pairing with a QR code and per-home device keys (LAN only). Status: implemented for the home network in `crates/vesta-link`, with the panel's "Add a phone" screens, in `vesta-hubd` (`--home`, `--data-dir`) and in the app with the hub (wall tablet, desktop panel), which announces the home on the home network too; the phone's app scans the code (next line) (`docs/architecture/pairing.md`, "Implementation status").
- The phone's app (the app built without `hub`): scan the code on the wall panel (or open its link from the phone's camera app), "<home> is ready", then the home's panel through the encrypted link, several homes with a switch and "Remove this home", and the link's outcomes in plain words. Keys: Android Keystore (sealed, out of backups) and the macOS keychain; Windows and Linux keep `0600` files. Status: Android checked on an emulator (the app's own scanner reading a home's code and joining it, joining by the link from an intent, the panel, a restart, removal; see `docs/architecture/pairing.md`, "The phone's app" and "Reading the code": on Android the app's own scanner, CameraX and ZXing, reads whenever Google's cannot read right now), macOS checked end to end with a debug build, also against the desktop app with the hub; iOS not built (no Apple developer account here); opening the app straight from the phone's camera needs the pairing domain's verification files.
- Dashboard rendered from `dashboard.json`, basic in-app editor (now with an arrange mode: press and hold a tile, then drag), themes, kiosk basics.
- First run: a new installation (`vesta-hubd --home DIR`, or the app) is a real, empty home that the panel walks through naming, the settings PIN, bringing things in and a first screen, with a sample home to look at first. Status: implemented, checked in a browser; not yet on the tablet (`docs/architecture/first-run.md`).
- Safe degradation from day one (see `AGENTS.md`, rule 7).

### v1.1 — Away from home
- Remote access over iroh (NAT traversal, relay fallback). Status: designed, the owner's decisions taken (2026-11-30), being built (`docs/architecture/away-from-home.md`). In short:
  - nothing is published, and phones learn the home's relays at home (a list an invitation can carry later);
  - on by default; an admin can switch it off ("Use it away from home");
  - guests and sensitive commands (with the phone's biometric prompt) work from away too;
  - strangers are ignored before the handshake;
  - pairing with the code on the panel stays home-only.

  Built: the gate before the handshake, the home reachable away, the phone's side (home network first, the relay as plan B), the phone's biometric prompt before a sensitive command (biometrics only, the owner's decision), and the switch and the words, and the phone's check tied to the faces and fingers set up when it joined (a new one keeps doors shut from that phone until the settings PIN is typed on it at home). On by default in release builds; an admin switches it off in Settings, Phones, and can keep doors for use at home. Next: the owner's real test (its steps: `docs/architecture/away-from-home-real-test.md`).
- Inviting someone who isn't here: an admin sends an invitation through any messenger, and the person's phone is let in once an admin types the number shown on it, without ever coming to the panel. It also covers devices without a camera. Status: designed and decided (`docs/architecture/invitations.md`; the owner, 2026-11-30, every decision as recommended); being built: the link and the hub's routes and notices are done and switched off; the screens and the invited phone's app come next. Not usable by a household until the step that also changes `AGENTS.md` rule 8 as the document words it.
- Multiple homes per client app (the switch and "Remove this home" are in the v1 phone app; reaching a home away from home is what is left).
- Push notifications via ntfy. Status: designed, waiting for the owner's decisions (`docs/architecture/notifications.md`). Admins are told of additions, invitations answered, refusals and a phone's first use from away. On Android, VESTA receives them through the ntfy app (UnifiedPush), encrypted end to end for each phone. iPhones cannot receive ntfy's pushes in VESTA's own app, so they need the project's own push relay (decision 1).
- The doorbell on a phone with VESTA on screen. Status: built: a notice made for a phone (who, when, the door linked to the doorbell behind the phone's face or fingerprint check) and a short vibration, over the link, with no push service (`web/src/phone/doorbell.ts`); the vibration not yet felt on a real phone. With VESTA off screen (another app, the phone locked or in a pocket) it waits for the notifications above.

### v2 — Doorbell, door access & energy
- Video doorbell: live WebRTC video, two-way audio, ring event, wake the panel.
- Door opening: motorized smart lock (stateful lock) or electric strike (momentary trigger), with biometric confirmation.
- Energy: EV chargers with a local API (V2C Trydan driver and the energy-flow charger widget: done; added from the panel by finding it on the home network ("Connect an app" → V2C; the charger does not announce itself, so the hub's own network is asked, gently): done, tested against mocked chargers only; the key for the charging hours, the solar panels and the battery from the panel (optional step when it is added; the charger's settings behind the settings PIN, through brand-free driver-declared settings; the key checked with one read before it is saved): done, tested against a mocked charger and cloud only; charging hours editable from the panel, stored in the charger, saved through V2C's cloud with an optional key, read from it when the hours editor opens and kept across restarts: done, tested against mocks only; a supervised check for the live test, `vesta-hubd v2c-hours` (reads; watches; a write experiment that changes one timer by a minute and puts it back, or with no timer set stores one only while the charger's schedule is off and says how to clear it; driver README, "The live check"): done, tested against mocks only; the live test itself: done on one real charger and V2C's real cloud (2026-11-30: the answer's shape, the charger's ID and a timer not set, all as the driver reads them; the timers numbered 0/1, as the driver assumes; the cloud's copy shows a write only after 2 to 4 s, so the save's read-back waits for it, and hours not shown in time are "sent", not failed; V2C's app writes its active preset into the first timer only, so a save writes one window into the first timer only and shows a second timer set elsewhere without writing it; the hours cannot be set over the charger's local API (V2C's own app uses Bluetooth or the cloud for them), so they go through V2C's cloud; driver README, "What the live check settled", and `second-timer.md`, whose steps would show whether the second timer could ever be written); saving hours from the panel not yet used on a real charger), power meters (e.g. Shelly Pro EM: the Shelly driver reads the Pro EM, Pro 3EM, EM Gen3 and Plus PM Mini as `power_meter` endpoints: done, tested against mocked devices only; no screen shows a meter on its own yet, only next to a charger).
- Full Android kiosk: Device Owner provisioning, LockTask, silent OTA.
- Shelly driver (Gen2 and later: relays, plugs, dimmers, covers, energy meters; push channel with polling as the fallback; added from the panel by finding them on the home network, a password asked only when one is set): done, tested against mocked devices only (`crates/drivers/vesta-driver-shelly/README.md`, "Unverified without real hardware"). Not yet: colour lights, sensors, door strikes (a pulse on a relay).

### Later
- Headless hub as a product (Docker image, `.deb`) + iPad wall panel (Guided Access / Single App Mode).
- Matter bridge: expose VESTA devices to Apple Home and Google Home.
- Optional Home Assistant bridge driver; MQTT / Zigbee2MQTT driver.
- APNs relay for iOS push: the only way an iPhone gets VESTA's notifications by itself (`docs/architecture/notifications.md`, section 3).

## Challenges & Risks

| Challenge | Why it is hard | Mitigation |
|---|---|---|
| Configuration from the UI (no JSON editing) | Largest chunk of work; decides whether VESTA is really out-of-the-box | Start with a simple editor; JSON is only the persistence format. A new installation now sets itself up from the screen (first run); what is left is mostly what no app offers yet (a real "connect an app" registration) and settings without a screen (renaming the home) |
| Android specifics | Device Owner needed for real kiosk and silent OTA; `go2rtc` can't be a Tauri sidecar on Android and can't run from writable storage (ship as `lib*.so` in `jniLibs`); Hub must live in a Foreground Service (done: the service starts the in-process hub itself, see `docs/architecture/android-hub.md`) | Early spike on real hardware |
| Pairing & secure tunnel | Must be right without inventing crypto; local proxy on every platform | iroh (QUIC/TLS 1.3), design review before implementation |
| Device APIs without a password (e.g. EV chargers on the home Wi-Fi) | Anyone on the network can already control them; their safety settings must never be touched by mistake | VESTA adds no exposure; drivers write only a closed list of everyday settings, tested (AGENTS.md rule 7) |
| Tuya onboarding | `local_key` requires a one-time Tuya cloud account; several protocol versions (3.3/3.4/3.5); data points need per-category mapping | Acceptable for v1; not the showcase driver for new users |
| Remote access behind CGNAT | Direct connection may fail; free relays are best-effort (n0 calls its public relays "suitable for development and testing") | Relay as plan B; WebRTC peer-to-peer for media. Which connections stay on plan B behind carrier-grade NAT is for the first real test to measure (`docs/architecture/away-from-home.md`, section 7) |
| Doorbell hardware | Few models offer two-way audio that `go2rtc` supports natively | Pick a model only after a spike |
| iPad as a wall panel | Apps can't turn the screen off; kiosk relies on Guided Access | Dim + black overlay; wake on device events |
| iOS push | APNs keys can't be distributed in an open-source repo, and only ntfy's own iOS app can receive ntfy's pushes (subscribed by hand) | Android first through ntfy (UnifiedPush); a project-run push relay for iPhones (`docs/architecture/notifications.md`) |
| Solar inverters without a local API | Some inverters only expose data through the vendor cloud | Dedicated power meter instead (e.g. a Shelly Pro EM on the inverter's line, `role: solar`) |
| Settings only a vendor cloud can change (e.g. a charger's hours) | Needs internet, an account and a key; undocumented details | Store the setting in the device, so it works offline; use the cloud only when the person saves or opens the editor (rate-limited), never for daily operation or on a timer; closed list of requests, tested |
| Homes with several routers | Extra routers left in router mode create separate networks (double NAT): the hub cannot discover or reach devices behind them, and phones on that network cannot find the hub | Setup runs a network check (several gateways or subnets, devices that never answer) and explains the fix in plain words, e.g. "put this router in bridge mode" |

## Open Questions
- **Doorbell recommendation** — mid-range, PoE, `go2rtc`-native two-way audio. Reolink doorbells are ruled out for now: talkback is not reliably available over RTSP/ONVIF.
- **Inverters without a local API** — e.g. Huawei SUN2000 without an SDongle: Modbus TCP on the home LAN has been closed since late-2021 firmware.
- **Tuya onboarding** without requiring a developer account: the plan is the Smart Life / Tuya Smart QR login (user code + QR, Tuya's device-sharing SDK — what Home Assistant has used since 2024.2) to fetch the local keys **once**, then local control only. Needs VESTA's own Tuya client registration (never reuse another project's). The sign-in is written and tested against a mocked service (`crates/drivers/vesta-driver-tuya/src/account`), but it has never run against Tuya's: the panel offers it only when a registration is set in the hub's environment (`VESTA_TUYA_CLIENT_ID`, `VESTA_TUYA_SCHEMA`), or in the build's for the Android app, and VESTA has none yet. Until then: `tinytuya wizard` + `vesta-hubd tuya-import`.

## Costs for Maintainers
End users pay nothing. Maintainers should expect:
- Apple Developer Program (yearly fee) to distribute the iOS/iPadOS app.
- Optionally, a domain for pairing universal links (a GitHub Pages subdomain also works).
- Google's developer verification requirements for Android apps distributed outside Play — to be reviewed before the first Android release.
