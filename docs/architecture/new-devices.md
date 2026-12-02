# Adding something new: a device out of its box

Status: **design, revised after an adversarial review ([findings and answers](#adversarial-review)); decided by the owner on 2026-12-01, every decision as recommended ([Decisions](#decisions-taken-by-the-owner-2026-12-01)); being built, one pull request per step of [the plan](#10-the-implementation-plan).** Step 1 (the Shelly driver speaks HTTPS, #69), step 2 (the contract and a made-up provider, #87: [as built](#the-contract-as-built-step-2)) step 3 (the borrowed radio over the link, #91: [as built](#the-borrowed-radio-as-built-step-3)) and steps 4a and 4b (Shelly's flow up to joining the Wi-Fi, #92, then saved first and protected; not offered yet: [as built](#shellys-flow-as-built-step-4a)) are built, and so is step 5 for Android (the phone's radio, compiled and tested without a phone, never run on one yet: [as built](#the-phones-radio-as-built-step-5-android)); nothing a household can use exists before the screens (step 6), which wait for the interface's redesign. It answers one request of the owner's: a household buys a Shelly device, wires it behind a switch, and adds it from VESTA's own screen without installing Shelly's app. Shelly is the first case; the shape is meant for every brand, and for Matter's "scan the code on the device" later ([section 6](#6-the-contract-what-a-driver-crate-offers)). Statements about Shelly, Android and Apple say where they were verified ([Sources](#sources-what-was-verified-and-where)); what only a real device can settle is listed on its own ([Unverified without hardware](#unverified-without-real-hardware)), and the plan answers it with real hardware before building on it ([step 0](#10-the-implementation-plan)). The screens are written down, not built: they wait for the interface's redesign ([section 5](#5-what-it-looks-like)).

## Why this needs a design
- **Today the panel adds Shelly devices that are already on the home's Wi-Fi** ([`crates/drivers/vesta-driver-shelly/README.md`](../../crates/drivers/vesta-driver-shelly/README.md), "Adding devices from the panel"): it listens for them on the home network, asks a password only when one is set, and lists what it found. A device out of its box is not on the Wi-Fi. Getting it there is done today with Shelly's app or the device's own page, and that is the missing step.
- **The step needs a radio next to the device.** A new device is reachable only through its own access point or Bluetooth, a few metres around it ([section 1](#1-the-ways-in-that-shelly-offers)). The Hub may be a tablet on another wall or a box in a cupboard.
- **It needs the household's Wi-Fi password**, the most valuable secret VESTA would ever handle, and it hands that password to something nearby that has not proven what it is, and that anyone nearby could have tampered with while it waited to be set up.
- **Every brand will ask the same.** Tuya's "EZ mode", other Wi-Fi brands and Matter's commissioning are the same story: a radio near the device, the home's network credentials, a hand-over. The answer must not be Shelly's alone (`AGENTS.md` rule 1).

## What is already decided
Not reopened here; the design is built on it.
- **`AGENTS.md`:** the Hub and the frontend never know a brand (rule 1); drivers are hub-only; the API never exposes device secrets, driver names or driver config; cryptography lives in Rust; the glossary of rule 9; safe degradation (rule 7): the wall switch works without VESTA, and VESTA never takes over what the device already does.
- **"Connect an app"** ([`accounts.md`](accounts.md)): the provider seam (`AccountProvider`, `AccountFlow`), the panel's brand-free steps, admin-only routes, sign-ins in the Hub's memory only, `Runtime::add_devices` all-or-nothing, device entries never serialized to a client, `AccountAnswer` redacted.
- **The Shelly driver** (its README): local only, no Shelly account; digest authentication with SHA-256; the password lives only in the Hub's `config.json` (`0600`), never in a log, an error or an answer; a closed list of requests that never writes settings.
- **Phones** ([`pairing.md`](pairing.md), [`away-from-home.md`](away-from-home.md)): roles (admin, member, guest), looked up on every request; phones reach the home over the encrypted link, and the Hub knows whether a phone's request came from the home network or from away; pairing with the code on the panel is accepted only on the home network; sensitive commands ask for the phone's own face or fingerprint check.
- **What the household can change** ([`capabilities.md`](capabilities.md)): a thing's name, its parts' names, its room, and a plain on/off part shown as a light, a plug or a switch (`PATCH /api/v1/devices/{id}`).

## The design in one paragraph
An admin starts "Add a thing" → "Something new" on their phone (or the iPad on the wall, or any VESTA app with Bluetooth that the person can hold next to the device). The phone does not set the device up itself: it **lends its Bluetooth to the home** for that one flow, over a connection of its own on the home network, and the home's driver for that brand does all the talking through it. The phone only scans for vendor devices the driver names, connects, and passes bytes, while the flow is on its screen, under rules of its own that the home cannot widen. The driver finds the new device, checks that **nobody has changed it** since it left the factory (a device waiting to be set up answers anyone nearby), and checks that **it is the one in front of the person**: they flip the wall switch they wired to it a number of times the screen chooses, when the screen says "Now", and the driver sees exactly that on the device it is connected to. It shows the Wi-Fi networks **the device itself** can hear and asks for the password. The password goes from the phone to the home over the link, is kept by the home in memory only (for an hour, for that phone, and reused only after that phone's face or fingerprint check, if the owner agrees: [decision 3](#9-decisions-for-the-owner)), and leaves it once, inside the request that gives the device its Wi-Fi, through the phone's Bluetooth. Once the device is on the Wi-Fi, the home finds it by the id it saw over Bluetooth, saves it with a password the home made, then tells the device that password, closes its access point and its Bluetooth set-up, and checks again that nothing was changed on the way, so nothing else can switch it. Its cloud connection is off from before it ever joins. The person names it and picks its room. Nothing brand-specific is in the Hub core, the panel or the phone: the brand lives in its driver, which offers this flow through the same seam as "Connect an app", grown by a few steps ([section 6](#6-the-contract-what-a-driver-crate-offers)).

## 1. The ways in that Shelly offers

Shelly's current generations (Gen2 and later: Plus, Pro, Gen3, Gen4) offer three ways to reach a device that is not on a network yet. Each is from the official documentation ([Sources](#sources-what-was-verified-and-where)); what the documentation does not say is in [Unverified](#unverified-without-real-hardware).

### Secure provisioning: the window everything happens in
Since firmware 1.7.5 (March 2026) a device that has never had an IP address keeps its **open access point and RPC over Bluetooth available for 15 minutes after it is switched on** (3 minutes on battery devices). Its state is in `Shelly.GetDeviceInfo`'s `provision` field (which needs no password):

| `provision` | Means | Access point and Bluetooth RPC |
|---|---|---|
| `pending` | never had an IP; the 15-minute set-up window | open |
| `confirmed` | it got an IP over Wi-Fi or Ethernet; a 5-minute grace window | still open |
| `complete` | the grace window ended | the access point off (unless it has a password), Bluetooth RPC off |
| `locked` | the set-up window ended without an IP | off until the power is switched off and on, or a reset; the device still advertises over Bluetooth with a "locked" flag (bit 5 of its flags block), connectable only for its generic profile |

Since 2.0.0, Bluetooth RPC "requires pairing for all devices (except during the initial setup window)": during `pending` and `confirmed` **connections are accepted without pairing, and without any password**. Shelly's "Sys" page says an access point given a password can never be made open again; its "WiFi" page says the password can be set back to `null` "to restore default". The two disagree; the design does not depend on either.

**What anyone nearby can do during the window.** Everything the API offers, unauthenticated: not only read, but also restore a backup or install a "default configuration" (`Sys.UploadBackup`, `Sys.RestoreBackup`, `Sys.UploadDefaultConfig`, `Sys.ApplyDefaultConfig` are "not gated" by the provisioning state), point the device at their own MQTT broker or outbound WebSocket (both of which the device's password does not protect: "Authentication"), add scripts, webhooks, a second Wi-Fi, an access-point password, an HTTPS certificate of theirs, or commission it into their Matter network. A default configuration is re-applied after a factory reset, except the long physical reset that clears it ("holding the system button for 30 seconds" on most devices, per the "Sys" page, which elsewhere also says a physical reset re-applies it). This is why the design checks the device's whole state before trusting it ([section 4](#as-it-left-the-factory)).

Devices on firmware older than 1.7.5 have no `provision` field and no window: their access point and Bluetooth RPC stay as configured, indefinitely. The Gen2 Plus devices that have a Gen3 or Gen4 replacement stopped at 1.7.x ("Firmware Update Policy"), so a Plus device from old stock may be on either side of 1.7.5.

### The device's own access point
- **Other side must:** join a Wi-Fi network named after the device (its SSID defaults to the device's id, e.g. `ShellyPlus2PM-…`), then call the RPC API at the device; the documentation's examples address it at `192.168.33.1`.
- **What is sent:** `WiFi.SetConfig` with `sta: { ssid, pass, enable }`; the password is write-only (`WiFi.GetConfig` never returns it). `WiFi.Scan` lists the networks the device hears, with their security (`auth`: open, WEP, WPA, WPA2, WPA/WPA2, WPA2-Enterprise) and signal.
- **Protected?** The access point is **open by default** ("Default is open network"). On a device that **left the factory with firmware 2.0.0 or later**, the device has an HTTPS certificate "issued by Shelly's internal PKI" and redirects plain HTTP to HTTPS (`enhanced_security`, on and permanent for those devices); a device that was only *updated* to 2.0.0 has no certificate and speaks plain HTTP. Shelly's internal authority is not published, so a client can encrypt with such a device but cannot check that it is a Shelly.
- **Told apart by:** the network's name (the device id) and, once connected, `Shelly.GetDeviceInfo`'s `id` and `mac`. Anyone can name a network that way.

### RPC over Bluetooth
- **Other side must:** be a Bluetooth Low Energy central: scan, connect, and use one GATT service (`5f6d4f53-5f52-5043-5f53-56435f49445f`) with three characteristics: data, TX control and RX control. A request is written as its length (4 bytes, big-endian) to TX control, then its JSON frame to data in chunks; the answer's length is read from RX control and the answer from data, in chunks (Shelly's knowledge base, "Communicating with Shelly devices via Bluetooth"). The frames are the same JSON-RPC as over HTTP, so every method in the API is available, `WiFi.Scan` and `WiFi.SetConfig` included.
- **What is sent:** the same requests as over the access point. Shelly's introduction to Gen2 says Bluetooth "makes the task of provisioning much easier".
- **Protected?** **Not during the set-up window**: no pairing is required, so the link is not encrypted unless the central pairs anyway. The documentation describes pairing for use *outside* the window (enable RPC, call `BLE.StartPairing`, then bond, "Just Works", up to 20 bonds); whether the same works *inside* the window, and whether it uses LE Secure Connections (which protects against a listener) or legacy pairing (which does not), is not documented. "Just Works" never protects against an active attacker. Firmware before 2.0.0 has no pairing at all.
- **Told apart by:** the manufacturer data that Shelly documents "in scan response" (so the phone must scan actively), with Allterco's id `0x0BA9`, a flags block (discoverable, auth enabled, RPC over Bluetooth enabled, in pairing mode; locked), and, documented for Shelly's Bluetooth sensors, a block with the device's MAC address. After connecting: `Shelly.GetDeviceInfo` (`id`, `mac`, `model`, `gen`, `ver`, `app`, `auth_en`, `provision`). On iOS, apps see a Bluetooth device only as an identifier the phone makes up, never its address (Apple, `CBPeer.identifier`), so the MAC can only come from the advertisement or the device's answer. Anything can advertise anything.

### A code on the device or the box
- **For Shelly's own set-up: none.** Nothing in the API documentation ties a printed code to provisioning by Wi-Fi or Bluetooth, and authentication starts empty (`auth_en: false`).
- **For Matter: yes.** Gen4 devices and several Gen3 ones (1PM Gen3 "as of 1.6.0-beta1", Plug S Gen3, Dimmer Gen3 since 2.0.0) have a Matter component; `Matter.GetSetupCode` returns the QR and the manual pairing code, which "can be obtained from the Shelly Cloud Application or the device's web interface", and "on some devices, there is standard Matter sticker attached with both codes". Matter's commissioning uses that code to set up an encrypted session before any credential is sent. That is the protected way in, and it is a different protocol ([section 6](#a-scan-the-code-on-the-device-flow-later)).
- Gen4 devices can also run Zigbee instead of Wi-Fi. Not considered here.

### The three, side by side

| Way | Other side must | Sends | Protected on the way | Real device vs pretend one |
|---|---|---|---|---|
| Its access point | Join its open Wi-Fi (leaving its own network), then HTTP or HTTPS | Wi-Fi name and password in `WiFi.SetConfig` | Plain HTTP on an open network: no. HTTPS on factory 2.0.0+ devices: against a listener yes, against an impostor no (the certificate cannot be checked) | Hardly: a network name and an id anyone can copy |
| Bluetooth RPC | Bluetooth LE central, GATT | the same | During the set-up window: no (no pairing required; pairing anyway is undocumented there) | Hardly: an advertisement and an id anyone can copy |
| Matter's code | A Matter commissioner (Bluetooth, then the device's network) | Matter's network credentials, inside a session keyed by the code | Yes | Yes: the code is on the device in the person's hands, and Matter adds device attestation |

"Hardly": `Shelly.GetDeviceInfo { ident: true }` returns a "cloud key", a token signed by Shelly's provisioning server whose public key the documentation publishes. It proves that someone once had a real Shelly's token, not that the device answering holds it (anyone can copy it), so it is a weak signal and the design does not rely on it.

**What this means.** With Shelly's own way in, nothing on the wire proves that the device is the one in front of the person, nothing protects the password from a listener during the set-up window, and the device trusts whoever reaches it first. The design cannot fix that; it can keep it short, close, checked by something physical, and checked again afterwards ([section 3](#3-the-wi-fis-name-and-password), [section 4](#4-after-it-joins), [section 7](#7-threat-model)), and leave the door open to Matter, which fixes it.

### Found while writing this: new devices may speak only HTTPS
The Shelly driver speaks plain HTTP and `ws://`, follows no redirect, and trusts no certificate (`src/http.rs`: "The devices speak plain HTTP"). A device that left the factory with firmware 2.0.0 or later (released 2026-07-13, "rolled out in phases") "will redirect all requests to HTTPS". If that redirect covers `POST /rpc` and the WebSocket, as "all requests" says, **the driver as built cannot control such a device at all, however it was added**, from the panel's "find on your Wi-Fi" too. Nothing could be checked without such a device. The plan settles it on real hardware first and makes HTTPS its first build step ([section 10](#10-the-implementation-plan), steps 0 and 1), with the device's certificate pinned when it is added.

## 2. Who does the talking

### The candidates, per topology
`AGENTS.md` names three: the wall tablet that is the Hub; a headless Hub on a small Linux box with an iPad on the wall; and, in development, macOS. The device being set up is wherever the person wired it: behind a switch, in a ceiling, in a metal box.

| | **The Hub's own Bluetooth** | **The Hub joins the device's access point** | **An admin's VESTA app lends its Bluetooth** (phone, iPad) |
|---|---|---|---|
| **Wall tablet (Hub)** | Android tablets have Bluetooth LE. The app needs "Nearby devices" (`BLUETOOTH_SCAN`, which can be declared `neverForLocation`, and `BLUETOOTH_CONNECT`; location on Android 11 and older), asked at runtime (a Device Owner tablet may be able to grant it itself; not checked here). **Range:** the tablet is fixed on a wall; the device may be rooms away inside a wall box, and the person who wired it must walk to the panel inside the 15-minute window | The tablet leaves the home's Wi-Fi while it is on the device's: phones lose the home, every driver loses its devices, for the whole set-up. Android asks the person to approve the network (`WifiNetworkSpecifier` shows a system dialog, and gives no internet) | Works the same as for a phone (the app is the same; the Bluetooth plugin is shared). The person stands next to the device with a phone |
| **Headless Linux box + iPad** | Some boxes have Bluetooth (a Raspberry Pi does), many do not (a NAS, a virtual machine, most mini PCs without a card). BlueZ over D-Bus, allowed by D-Bus policy to the user the Hub runs as (not checked here). The box sits in a cupboard | A box on Wi-Fi leaves the home network; one wired by Ethernet with a spare Wi-Fi card could join without leaving it, the one case where this is harmless, and rare | The iPad on the wall or any admin phone: both are VESTA's client app, both have Bluetooth |
| **macOS (development)** | CoreBluetooth, behind the system's Bluetooth permission for the app (`NSBluetoothAlwaysUsageDescription`); the development loop uses a pretend radio instead ([section 8](#8-testing-without-hardware-and-what-to-buy)) | The Mac leaves its network | The desktop app could lend its radio like a phone (later) |
| **Who must be where** | At the panel or the box | Anywhere in the device's range | Next to the device, which is where the person who wired it already is |
| **Matter later** | A Hub with Bluetooth could commission | Matter does not use an access point | Phones are what Matter commissioning is built around |

### Phone does the whole near part, or phone lends its radio
Two shapes for "an admin's phone does the near part":
- **The phone runs the brand's set-up itself** and hands the result (the device's id and address) to the home. That puts brand code on the phone: `AGENTS.md` keeps drivers hub-only, and the client app is built without them (iOS never compiles the Hub). Every new brand, and every fix to one, would wait for a phone app release, and a phone's app may be months old.
- **The phone lends its radio; the home's driver does the talking.** The phone exposes a small, brand-free set of Bluetooth operations (scan, connect, write, read, subscribe, close) to the home over the link, for one flow at a time. The driver, in the Hub, speaks Shelly through it. This is how a Bluetooth proxy works: the radio knows nothing of what it carries.

**Recommended: an admin's VESTA app lends its Bluetooth, and the home's driver does the talking** ([decision 1](#9-decisions-for-the-owner)). It is the only candidate that works for every topology, puts the radio where the person already is, leaves the home's own network alone, keeps brands in drivers, and is the shape Matter needs. Its costs:
- **The household needs an admin's phone (or the iPad) with VESTA.** A home with only the wall tablet must add a phone first; the panel says so ([section 5](#on-the-wall-panel)).
- **The Wi-Fi password crosses the link twice** (typed on the phone, sent to the home, sent back inside the driver's request). The link is encrypted end to end, and [section 3](#3-the-wi-fis-name-and-password) keeps it on the home network.
- **Round trips.** Each Bluetooth operation crosses the home network once. At home that is milliseconds; Shelly's own guidance waits a second between the length and the frame anyway. The driver keeps reads small (one component's status, not the whole device's) for that reason.
- **A new kind of trust.** The home can ask an admin's phone to talk to nearby devices. [The rules below](#the-borrowed-radio) bound it on the phone's side, and [section 7](#7-threat-model) says what is left.

**What the others would add later:**
- **The wall tablet's own Bluetooth** ("Set it up from here"): the same plugin in the app with the Hub, for a device close enough to the panel, for a household without a phone in VESTA. A second step, once the phone has proven the flow.
- **A Linux Hub's Bluetooth (BlueZ):** a headless Hub always has a client (the iPad), which already lends its radio. Low value; not planned.
- **The access point, on any side:** never for the Hub (it takes the home off its network). On a phone it would add a system prompt to join a network, take the phone off the home's Wi-Fi (and so off the link) mid-flow, and still not prove the device. Not planned; every Shelly of the current generations has Bluetooth.
- **Android's Companion Device Manager:** the system's own chooser of a nearby device, which the home could not steer at all. It would replace VESTA's list with a system dialog. Worth trying after the first version, as a further bound on the radio.

### The borrowed radio
What crosses between the home and the phone (built in [step 3](#10-the-implementation-plan)):
- **Its own connection**, `vesta/radio/1`, opened by the phone to **the home's endpoint on the home network** (never the endpoint for away, which accepts `vesta/api/1` only: [`away-from-home.md`](away-from-home.md)). The person is next to a device in the house, so nothing is lost, and the Wi-Fi password never travels through a relay, even encrypted. The routes that carry it refuse requests from away too ([section 3](#its-path-hop-by-hop)).
- **Only an admin phone's key**, checked in the hook and looked up again on every operation, like every route.
- **Bound to one flow**: the phone names the flow's session; the home accepts the radio only from the phone that started it.
- **The phone's own rules**, enforced whatever the home asks, because a compromised home, or a fake one a phone was tricked into joining, would ask anything:
  - it lends its radio only while the "Something new" flow of that home is on its screen, only on a direct connection that it itself sees on its current Wi-Fi (never through a relay), and stops when the person leaves the flow, locks the phone or switches apps; the screen says "Talking to {{model}}" while connected;
  - it scans only for advertisements that carry a **vendor** manufacturer id or a **vendor** service named by the flow's filter, never for a standard Bluetooth profile, never for the platforms people carry (Apple's, Google's, Microsoft's, Samsung's company ids), and refuses to connect to anything that advertises or offers a standard input device (HID, `0x1812`) or any other standard profile beyond the generic ones;
  - it touches only the characteristics of the filter's services;
  - **it never pairs or bonds in the first version**, whatever the home asks;
  - at most one connection, operations of at most 512 bytes, 2,000 operations and 15 minutes per flow (built: [step 3](#the-borrowed-radio-as-built-step-3)), and stopping or running out of time ends it whatever the home does.
- **What the filter is for.** The provider declares its filter (Shelly: Allterco's manufacturer id, Shelly's RPC service), and the phone narrows to it. Against a driver's bug that is a real bound; against a compromised home it is not, since the home sends the filter. What bounds a compromised home is the list above: vendor devices only, nothing standard, no pairing, only while the person is in the flow at home.
- **Never logged.** Payloads are not logged on either side, ever: they may carry the Wi-Fi password. Only operation kinds, sizes and outcomes are; this covers Rust, Kotlin and Swift, and a test reads the phone's log too ([section 8](#what-the-mock-needs)).
- **Out of the WebView.** The radio connection is handled in Rust on the phone (the app's link layer, calling the Bluetooth plugin directly); the page only says "lend" and "stop". No byte of what the driver writes passes through JavaScript.
- **The panel never holds a radio session in the first version.** Its "Something new" only explains what to do on a phone; it does not start a session, so it cannot hold the home's one "Something new" slot.

## 3. The Wi-Fi's name and password

### Where they come from
- **The password: always typed by a person.** No platform VESTA runs on gives it to an app: Android returns `"*"` for a saved network's key (`WifiConfiguration.preSharedKey`), and lists saved networks only to a Device Owner or system apps; Apple documents no API that returns one; a Linux Hub could read NetworkManager's files only as root, which VESTA must not be. It is usually on a sticker on the router, and the screen says so. **It is sent exactly as typed**: a Wi-Fi password may begin or end with spaces, so the trimming the panel applies to other answers (`cleanAnswer`) must not apply to it.
- **The name: from the device's own scan.** `WiFi.Scan` returns the networks the device hears from where it is installed, with their signal and security. No permission is needed on the phone; it also tells, before anything is sent, whether the device can reach the home's Wi-Fi from where it is. Reading the name the phone or the tablet is on would cost a permission each: Android hides it without location access (`WifiInfo.getSSID()` returns `WifiManager.UNKNOWN_SSID`), iOS needs an entitlement and location access or a VPN configuration (`NEHotspotNetwork.fetchCurrent`). Not worth it: the list from the device is better information.
- **A hidden network** (`ssid: null` in the scan) can be typed by name ("My Wi-Fi isn't in the list").
- **Which one is preselected:** the one the household used for the last device, if the home still has it ([decision 3](#9-decisions-for-the-owner)); otherwise none. Never "the strongest": that may be a neighbour's.
- **Refused before anything is sent:** WPA2-Enterprise networks (they need a user name; `auth: 5`) and WEP. An open network is allowed with a warning. A security value the documentation does not list (a newer device may report WPA3) is offered with a password field, and the device's own join decides.

### Keeping them for the next device
An installer sets up five devices in one afternoon. Typing the Wi-Fi password five times is a cost; keeping it is another. [Decision 3](#9-decisions-for-the-owner) for the owner:

| | What it costs | Where it lives |
|---|---|---|
| **(a) Never kept.** Typed for every device. | Typing; a household that does not know it looks for the router every time. | The flow's memory, until the device has joined. |
| **(b) Kept in the home's memory, for the phone that typed it, for an hour after its last use, and reused only after that phone's face or fingerprint check (or the settings PIN on a phone without one). Recommended.** | The check every time it is reused. Within the hour, someone holding that phone *and* its owner's face or finger could have it sent to a device of theirs. Gone after a restart. | The Hub's memory only, zeroed when dropped. Never written to the home folder. |
| **(c) Kept by the home for good, used with the settings PIN.** | A new copy of the Wi-Fi password at rest in the home folder, readable by whoever has the folder or a backup of it (the Hub's operating system keeps its own copy, protected by the system). Anyone who gets a device of theirs set up with the PIN learns it. | `wifi.json` in the home folder, `0600`. It would also have to be kept out of the system's backups, which nothing does for the home folder today ([below](#found-while-answering-the-review-the-wall-tablets-backups)). |

The face or fingerprint check matters because a phone is not always in one person's hand: in the headless topology the iPad on the wall *is* an admin phone ([`pairing.md`](pairing.md)), and anyone walking past it within the hour could otherwise reuse the installer's password. Whatever is chosen, **the home never shows a kept password back**: the screen says "Use the password you typed for {{network}} earlier?" and offers "Use another".

### Never in the API, a log or the panel's state
- **The API.** The password is in one request body only (`POST …/wifi`); no answer, no session step, no snapshot and no WebSocket message carries it. A kept one shows as the network's name in the step's `remembered`, never as the password; the phone asks for it with `remembered: true`.
- **Its type.** `WifiPassword` prints as `<redacted>`, has no `Serialize`, and is zeroed when dropped. The flow receives it as that type, never as `&str` ([section 6](#the-wi-fi-seam)). The frame the driver builds for it is made in room set aside first and zeroed when dropped (`Zeroizing`); the link's own copies on the way (its frames, their base64) are not zeroed yet: that comes with step 5, which touches the phone's side. That cannot cover every copy: the HTTP body's buffers, the QUIC stack's and the Bluetooth stack's are out of reach. The honest claim is "dropped as soon as it has been sent, and never written anywhere by VESTA".
- **Logs.** Neither the Hub, the driver nor the phone logs a radio payload or a request frame that may carry it. A test captures the whole log of a flow (the Hub, the phone's Rust side, and Android's log for the plugin) and looks for the password and the device's password, as `tests/password_never_logged.rs` does today.
- **The panel's state.** The field holds what is typed until it is sent, and is cleared then; it is never in the store, the URL, the screen's saved state or anything restored after a reload.
- **The phone's keyboard and autofill.** The field stays a password field even when "Show" is on (the revealed text is shown beside it, not by turning the field into plain text, which today's secret field does: a keyboard may learn what is typed into a plain field), and asks the system not to offer to save it.
- **What VESTA cannot control.** A JavaScript string cannot be zeroed. Android's "Bluetooth HCI snoop log", a developer option, records every Bluetooth frame, the password included, if the phone's owner has turned it on. A core dump of the Hub's process would hold it; on Linux the Hub can ask not to be dumped (`PR_SET_DUMPABLE`).

### Its path, hop by hop

| Hop | Protected by | Who can read it |
|---|---|---|
| Typed on the phone | — | The person, and anyone looking over their shoulder |
| The page to the phone's local proxy (`127.0.0.1`, in the app's process) | The app's process | The phone |
| The phone to the home | The link (iroh: QUIC with TLS 1.3, both keys proven). **`POST …/wifi` and every "Something new" session are refused from away** (the Hub knows a phone's request came from away), so this hop never goes through a relay | Nobody else |
| In the home | The Hub's memory, `WifiPassword` | The Hub's process |
| The home back to the phone, inside the driver's `WiFi.SetConfig` frame | The radio connection (home network only) | The phone's Rust layer, briefly |
| **The phone to the device, over Bluetooth** | **Nothing during the set-up window** (pairing is not used in the first version; [decision 2](#9-decisions-for-the-owner)) | **Anyone with a Bluetooth sniffer in range while it is sent** (a sniffer with a good antenna can be tens of metres away, though the person is a few metres from the device) |
| On the device | Write-only in its configuration; its backups, which contain "Wi-Fi passwords", can be made only once set-up is over, and only with the device's password once it has one, which [section 4](#4-after-it-joins) gives it at once | Whoever has the device's password, or reaches it through a channel the password does not cover (MQTT, an outbound WebSocket), which the checks of [section 4](#as-it-left-the-factory) make sure are off |

### What protects it on the last few metres
The weakest hop is the last one, and it is Shelly's documented way in. The design does what it can:
- **Short.** The password crosses once per typed attempt, in one request, within the device's 15-minute window; at most 3 attempts per device, since each wrong one also crosses in the clear.
- **Close.** The person stands next to the device; the list puts the closest first.
- **To an untouched device.** Only after the device was found as it left the factory ([section 4](#as-it-left-the-factory)).
- **To the right device.** Only after the person's physical check passed ([section 4](#before-the-password-is-the-person-looking-at-this-device)).
- **Encrypted later, if real devices allow it.** The documented route (`BLE.StartPairing`, then bonding) may work during the window too. The plan's hardware check ([step 0](#10-the-implementation-plan)) finds out, with a sniffer, whether it does and whether it encrypts (LE Secure Connections). If it does, pairing can be added after the physical check, with the bond removed from the device afterwards (`BLE.DeletePairedDevice`); the phone keeps an entry in its own Bluetooth list, since Android offers apps no way to remove one. Not in the first version ([decision 2](#9-decisions-for-the-owner)).
- **Not the device's password.** The password VESTA gives the device never crosses Bluetooth ([section 4](#the-order-of-things)).

## 4. After it joins

### The order of things
The near part runs over the borrowed radio while the device is `pending`; the far part runs on the home network. Each step says what it sends; the requests are a closed list of their own ([below](#the-set-up-requests-a-closed-list)).

**Near, over the phone's Bluetooth:**
1. **Find.** Scan actively with the provider's filter for about 5 s. Leave out devices whose flags say "RPC over Bluetooth" off; remember those that say locked, for the "stopped waiting" message. Sort the rest by signal, closest first, without dropping faint ones (a real device in a metal box may be faint while an impostor is loud). Untrusted: names are cleaned and cut like every name.
2. **Who is it.** Connect; `Shelly.GetDeviceInfo`. On firmware with secure provisioning, `provision: pending` decides: anything else is "already set up". On older firmware (no `provision`), a device with a Wi-Fi of its own that it is connected to is "already set up"; one with a Wi-Fi configured but not connected (a failed earlier attempt) is offered again. `auth_en` must be false.
3. **What is it.** `Shelly.GetStatus` and `Shelly.GetConfig`. A device with no part this home can show stops here, untouched: "VESTA can't use this one yet". It is never put on the Wi-Fi for nothing.
4. **As it left the factory** ([below](#as-it-left-the-factory)). Anything changed: "Someone has changed this one", nothing sent.
5. **Is it this one** ([below](#before-the-password-is-the-person-looking-at-this-device)).
6. **Which Wi-Fi.** `WiFi.Scan`; the person chooses and types the password (or a kept one is used).
7. **Cloud off** (if the owner agrees, [decision 5](#9-decisions-for-the-owner)): `Cloud.SetConfig { enable: false }`, before the device can reach the internet.
8. **Join.** `WiFi.SetConfig { sta: { ssid, pass, enable: true } }`, then `WiFi.GetStatus` every second for up to 30 s. Its documented states are `disconnected`, `connecting`, `connected` and `got ip`; the failure itself (`sta_connect_fail`, with a reason) is a notification, which may or may not reach a Bluetooth client. So: `got ip` (with the device's address) is success; anything else after 30 s is "It couldn't join", with "it may be too far" when the device's scan heard the network faintly. A wrong password can be corrected while the window lasts, at most 3 times. `got ip` moves the device to `confirmed`.

**Far, on the home network:**
9. **Find it there.** The address it reported must be a private address on the Hub's own network; ask it `Shelly.GetDeviceInfo`, whose `id` must be the one seen over Bluetooth. Otherwise listen for `_shelly._tcp` for up to 20 s and ask each device heard, as the driver does when a device moves. Not found: "It's on your Wi-Fi, but your home can't find it" ([section 5](#when-it-goes-wrong)); nothing is saved.
10. **HTTPS, if it has it.** A device that redirects to HTTPS is reached over HTTPS, and its certificate's public key is pinned in its entry from then on. It cannot be checked against Shelly's authority, which is not published; pinning makes it stable, and a pinned device is never spoken to over plain HTTP again. A certificate of someone else's, installed during the window, is caught by the checks of step 4 and step 13 (to the extent the device reports it: [Unverified](#unverified-without-real-hardware)).
11. **Save first, then tell the device.** The Hub makes a password (32 random bytes, base64url) and **saves the device's entry with it**, marked "protection pending" (`Runtime::add_devices`, all or nothing, the file `0600`). If a device with the same Shelly id is already in the home (it was reset and is being set up again), its entry is **replaced**, keeping its name, room and screens, rather than a second one added. The device is live at once: with no password set on it yet, the driver's requests are simply never challenged. **Never the other way round**: a device told a password the home failed to save would be locked to everyone but a reset.
12. **Protect it.** Immediately before, `Shelly.GetDeviceInfo` again: if `auth_en` is now true, someone else has put a password on it since step 2; the entry is removed and the person is sent to reset it ("Someone else put a password on it"). Otherwise `Shelly.SetAuth { user: "admin", realm: <id>, ha1: SHA-256("admin:<id>:<password>") }`, over HTTPS when the device has it, then one request with the password to prove it. The device never sees the password itself, only `ha1`, which is as good as the password for its digest authentication: it is protected like the password, and never crosses Bluetooth. Then `WiFi.SetConfig { ap: { enable: false } }` and `BLE.SetConfig { rpc: { enable: false } }` on **every** firmware, read back with `WiFi.GetConfig` and `BLE.GetConfig`: the device's own secure provisioning would close both only 5 minutes later, would not close an access point someone gave a password, and whether its password covers Bluetooth RPC is not documented.
13. **Check again.** The checks of step 4, now authenticated over the home network, after the access point and Bluetooth RPC are closed: anything a relay or a passer-by changed during the flow shows up here. Anything changed: the entry is removed, the device is reset by the person ("Someone has changed this one").
14. **Done.** The "protection pending" mark is cleared. The panel asks for its name, what it switches, and its room, through the routes that exist (`PATCH /api/v1/devices/{id}`).

**Nothing after the save is left to chance.** Steps 11 to 14 run in a task of their own in the Hub, which cancelling the flow, closing the screen, the session's idle timer or a newer session cannot stop (the seam's `saved` hook, [section 6](#the-new-steps)). If the Hub restarts in between, the "protection pending" mark (not a secret) is still in the entry: the thing shows "No password yet" in "Things in your home", with "Protect it", which runs steps 12 and 13 again (the set-up list's requests, over the home network). If `SetAuth` keeps failing, the thing stays in the home, working and saying so plainly.

The person can cancel at any step before the save. Before step 7 the device is untouched (or only has its cloud off). Between steps 8 and 11 it is on the Wi-Fi with no password and in no home: "Something already on your Wi-Fi" can add it later, as today, and it then shows "No password yet" with "Protect it", which runs steps 12 and 13.

### As it left the factory
Anyone in range during the window can change a waiting device without a password ([section 1](#secure-provisioning-the-window-everything-happens-in)), and some of those changes outlive VESTA's password: MQTT and an outbound WebSocket are not covered by it, an access point with a password stays up, a default configuration survives a reset. So before the Wi-Fi password is sent (step 4), and again after the device is protected (step 13), the driver reads its whole state and goes on only if it is a factory state:
- `Shelly.GetConfig`: MQTT off; outbound WebSocket off; no second Wi-Fi (`sta1`); the access point without a password and its range extender off; UDP RPC off; no debug-log targets; the cloud server at its default; Bluetooth settings at their defaults;
- `Script.List`, `Webhook.List`, `Schedule.List` and `KVS.List` empty;
- `Sys.GetStatus`: no default configuration installed (`default_config.exists` false);
- `Matter.GetStatus` on devices with Matter: no Matter network joined (`num_fabrics` 0);
- no HTTPS certificate of a user's installed (how a device reports that is to be confirmed on hardware).

What a factory-fresh device of each model really holds (a script or a key a model ships with) must be read off real devices first ([Unverified](#unverified-without-real-hardware)), so a fresh one is never refused. A changed device is not "fixed" by VESTA: the person resets it, with the long reset that also clears a default configuration, and starts again.

### Before the password: is the person looking at this device?
Anything can advertise itself as a new Shelly, and the one thing a pretend one cannot do is see the person's hand on the real device. So before the Wi-Fi password is sent, the driver asks for something physical that only the real device sees, in a way a pretend device cannot guess ([decision 6](#9-decisions-for-the-owner)):
- **A device with a switch input** (1PM, 1 Mini, 2PM, dimmers): "When the screen says Now, flip the wall switch you wired to it {{count}} times." The flow picks `{{count}}` (2 to 5) and the moment of "Now" (anywhere from 3 to 11 s on) at random. It reads the input's own status (`Input.GetStatus`, or the output that follows it) four times a second from the moment it connects until a fixed end, the same way whatever it sees, and decides only then. So nothing on the radio tells a pretend device when "Now" was or whether its count was right. It passes only with no change before "Now", the first flip within 2 s of it, and exactly `{{count}}` flips within 15 s after it. (Changed from 2 to 4 flips "a few seconds later" by the review of step 4a.)
- **A plug:** the same with its button.
- **At most three tries per flow**; then "That wasn't it", and nothing is sent.
- **A device with neither input nor button** (a meter): the person types the last four characters of the code on its label, which the flow compares with the address the device reported. That address must be the one its advertisement carries, and no other advertisement nearby may claim the same last two bytes. The label is not a secret (the device advertises its address); those two rules are what the check rests on. Never a yes/no question showing the expected characters, which anyone would answer "yes". Whether Shelly's labels carry the id or the MAC is not verified.
- **Never by switching it from VESTA.** The driver could switch the relay and ask "did it click?", but a relay may drive something other than a lamp (a pump, a door opener), and the device's wiring is the installer's. Watching the person's own action needs no write.
- **Two devices claiming the same id or address nearby:** nothing is sent; "Two things nearby say they are this one".

What it does not stop: a relay that is connected to the real device and re-advertises it sees the real flips and passes. Such an attacker could equally just listen ([section 3](#its-path-hop-by-hop)). The check stops an impostor that has to guess; it does not stop a prepared one.

### Its password
[Decision 4](#9-decisions-for-the-owner): VESTA gives every device it sets up a password that the home makes and keeps, and nobody ever sees (the API never shows a device secret). Why:
- Without one, **anything on the home network can switch it**: a guest's phone on the Wi-Fi, a compromised gadget.
- Without one, anything on the home network can also **read the household's Wi-Fi password back**: the device's backups hold "Wi-Fi passwords" and, once set-up is over, can be made and downloaded (`Sys.CreateBackup`, `/backup.zip`), behind the device's password only if it has one.
- The driver already knows how to talk to a protected device (digest with SHA-256; its README, "Passwords").

Its costs, each put to the owner:
- **Shelly's app, Home Assistant or anything else can no longer use the device on the home network without that password**, which nobody knows. The way back is the device's reset (below), or VESTA taking the password off when the thing is removed from the home ([decision 8](#9-decisions-for-the-owner)).
- **Nobody can update its firmware either** (its page needs the password, and its cloud is off): [decision 9](#9-decisions-for-the-owner).
- **If the home's folder is lost** (the tablet breaks, its storage is wiped), the passwords go with it, and every device VESTA set up must be reset on the device itself, which for a device in a wall box may mean opening it: [decision 10](#9-decisions-for-the-owner).

### Its access point and Bluetooth
- **Closed by VESTA on every firmware**, right after the device has its password (step 12), and read back. The device's own secure provisioning would close them 5 minutes later on firmware 1.7.5 and later, but not an access point with a password, and not at all on older firmware.
- **Bluetooth itself stays on** for what it does besides set-up (Shelly's sensors, BTHome), which VESTA does not touch; only RPC over it is off.
- Both come back with the device's reset.

### Its cloud setting
[Decision 5](#9-decisions-for-the-owner): off on devices VESTA sets up, set over Bluetooth before the device joins, so it never connects to Shelly's cloud. VESTA does not use it (`AGENTS.md`: no cloud dependency for home control), it has no account to bind the device to, and an unused connection to a vendor is exposure for nothing. Its cost: Shelly's app cannot reach the device from away without a reset. Whether a device's update notices depend on its cloud is not documented.

### What the household can still do without VESTA (rule 7)
- **The wall switch always works.** The device switches its output from its own input with no network at all; VESTA never sends an input-mode setting (the README's closed list, and the set-up list below has none either). The default input mode is the factory's, which the first device must confirm.
- **The device keeps its own protections** (overpower, overtemperature, a cover's obstruction handling): nothing here touches them.
- **It can always be reset and set up again with Shelly's own app.** A factory reset on the device itself (a button or a power sequence that depends on the model; the provider states it per model once checked on hardware, and it is the long reset that also clears a default configuration) clears the Wi-Fi, the password and the cloud setting, and starts a new 15-minute window. Shelly's app or VESTA can then set it up again. Nothing VESTA does can disable the physical reset ("A default configuration cannot disable the physical reset", Shelly's "Sys" page; VESTA never installs one).
- **If the Hub, the Wi-Fi or VESTA fails**, the device keeps switching from its wall switch. Its own page stays reachable only with its password, which only the home has (decision 4's cost).

### Firmware updates: out of scope
VESTA does not update devices, during set-up or after. An update changes how a device behaves (2.0.0 added the HTTPS redirect that this driver does not follow yet; 2.2.0 renamed some devices' ids, which broke every stored password until 2.2.1 put them back), needs Shelly's servers and the internet, restarts the device, and may take two passes. Starting one from the home is a decision with its own design: who chooses when, what is shown, what happens to a device mid-update. Until then the closed list keeps `Shelly.Update` out, and a new device is set up with the firmware it came with. **What that costs is not small**: a device VESTA protected and took off the cloud cannot be updated the way Shelly offers either, so it keeps its factory firmware and misses security fixes (2.0.0's included an authentication bypass in its update page). That is [decision 9](#9-decisions-for-the-owner).

### The set-up requests: a closed list
A separate list from the driver's everyday one (`rpc::Request`, which never writes settings and stays so). Used only by the "Something new" flow and by "Protect it", asserted by a test like the everyday list.

| Request | Over | When |
|---|---|---|
| `Shelly.GetDeviceInfo`, `Shelly.GetStatus`, `Shelly.GetConfig`, `Input.GetStatus`, `Switch.GetStatus`, `WiFi.GetConfig`, `WiFi.GetStatus`, `WiFi.Scan`, `Script.List`, `Webhook.List`, `Schedule.List`, `KVS.List`, `Sys.GetStatus`, `Matter.GetStatus` | Bluetooth | reading, steps 2 to 8 |
| `Cloud.SetConfig { enable: false }` | Bluetooth | step 7, only with decision 5 |
| `WiFi.SetConfig { sta: { ssid, pass, enable: true } }` | Bluetooth | step 8, at most 3 times |
| `Shelly.GetDeviceInfo` | home network | steps 9 and 12 |
| `Shelly.SetAuth` (`admin`, its id, `ha1`) | home network | step 12, once, after the entry is saved |
| `WiFi.SetConfig { ap: { enable: false } }`, `BLE.SetConfig { rpc: { enable: false } }`, then `WiFi.GetConfig`, `BLE.GetConfig` | home network | step 12 |
| The reads of step 4 | home network | step 13 |

Never sent by this flow: anything else, and in particular `Shelly.FactoryReset`, `Shelly.ResetWiFiConfig`, `Shelly.Update`, `Shelly.Reboot`, input modes, power limits, profiles, script code, `Sys.*Backup` and `*DefaultConfig`.

## 5. What it looks like

In the glossary's words: nothing says server, address, token, driver, endpoint. "Shelly" and the model's name are data from the provider (rule 1), never written in the panel. `{{brand}}` is the provider's name ("Shelly"), `{{model}}` the device's name as the provider gives it ("Shelly 1PM Gen4"), `{{count}}` the number of flips the flow chose, `{{network}}` the Wi-Fi's name, `{{name}}` what the person called the thing. Text marked *(provider)* is supplied by the driver in both languages, because it depends on the brand or the model. Spanish writes "wifi" as the existing documents do. These are what the redesign's screens are built from; where they sit in the settings is the redesign's to place.

### Where it starts
| Screen | English | Spanish |
|---|---|---|
| Settings → Things in your home → **"Add a thing"** (admins only) | "Add a thing" | "Añadir algo" |
| Its three choices | **"Something new"** · "Still in its box, or never set up." / **"Something already on your Wi-Fi"** · "Already working with its own app." / **"From another app"** · "Bring in what an app you use already has." | **"Algo nuevo"** · "Recién sacado de la caja, o sin configurar nunca." / **"Algo que ya está en tu wifi"** · "Ya funciona con su propia app." / **"Desde otra app"** · "Trae lo que ya tiene una app que usas." |
| "Something new": which kind (one button per provider that adds new things; shown even with one) | "What did you get?" · each: `{{brand}}` and its line *(provider)*, e.g. "Switches, plugs, dimmers and blind controllers" | "¿Qué has comprado?" · cada uno: `{{brand}}` y su línea *(proveedor)*, p. ej. "Interruptores, enchufes, reguladores y controles de persiana" |

"Something already on your Wi-Fi" is today's search for Shelly devices; "From another app" is today's "Connect an app". Members and guests never see "Add a thing".

### On the wall panel
The first version has no radio on the panel ([section 2](#2-who-does-the-talking)); it starts no session.

| When | English | Spanish |
|---|---|---|
| "Something new" on the panel | "Do this next to it, with your phone". "1. Open VESTA on your phone. 2. Tap Add a thing, then Something new. Your phone talks to it directly to set it up." | "Hazlo a su lado, con tu móvil". "1. Abre VESTA en tu móvil. 2. Toca Añadir algo y luego Algo nuevo. Tu móvil le habla directamente para configurarlo." |
| No admin phone in the home yet | "First add your phone to your home." Button "Add a phone" | "Primero añade tu móvil a tu casa." Botón "Añadir un móvil" |
| The iPad on the wall (a client with Bluetooth) | As on a phone, below | Como en un móvil, abajo |

### On the phone, step by step
| Step | English | Spanish |
|---|---|---|
| Get it ready *(the window's length is provider text)* | "Get it ready". "1. Wire it as its instructions say. 2. Switch the power on. 3. Stand next to it with this phone." "It waits about 15 minutes after the power comes on. If it takes longer, switch the power off and on again." Button "It's on" | "Prepáralo". "1. Conéctalo como dicen sus instrucciones. 2. Da la corriente. 3. Ponte a su lado con este móvil." "Espera unos 15 minutos desde que le llega la corriente. Si tardas más, quita la corriente y vuelve a darla." Botón "Ya tiene corriente" |
| Before the system asks for Bluetooth (first time only) | "This phone talks to it directly, without the Wi-Fi, to set it up. Your phone will ask you to allow it." Button "Continue" | "Este móvil le habla directamente, sin el wifi, para configurarlo. Tu móvil te pedirá permiso." Botón "Continuar" |
| Not allowed | "VESTA can't look for it without that permission. You can allow it in this phone's settings." Button "Open settings" | "VESTA no puede buscarlo sin ese permiso. Puedes darlo en los ajustes de este móvil." Botón "Abrir ajustes" |
| Bluetooth is off | "Turn on Bluetooth on this phone." | "Activa el Bluetooth de este móvil." |
| Android 11 or older with location off (those phones need it to look nearby) | "Turn on “Location” on this phone. Older phones need it to look for things nearby." | "Activa «Ubicación» en este móvil. Los móviles más antiguos lo necesitan para buscar cosas cerca." |
| The phone is not on the home's Wi-Fi | "Connect this phone to your home's Wi-Fi first." | "Conecta antes este móvil al wifi de tu casa." |
| Looking (about 5 s) | "Looking near you…" | "Buscando cerca de ti…" |
| One found | (straight on) | — |
| Several found, closest first | "Which one is it?" · each "{{model}}"; "The closest one is first." | "¿Cuál es?" · cada uno "{{model}}"; "El más cercano sale primero." |
| Connected, from here on, small, under the title | "Talking to {{model}}" | "Hablando con {{model}}" |
| Checking it (step 4, a second or two) | "Checking it…" | "Comprobándolo…" |
| Is this the one? *(provider: the switch or the button)* | "Is this the one?" "When the screen says Now, flip the wall switch you wired to it {{count}} times, slowly." / "When the screen says Now, press the button on it {{count}} times." Then, large: "Now" | "¿Es este?" "Cuando la pantalla diga Ya, acciona {{count}} veces, despacio, el interruptor de pared que le has conectado." / "Cuando la pantalla diga Ya, pulsa {{count}} veces el botón que tiene." Luego, en grande: "Ya" |
| Seen | "That's the one." (goes on by itself) | "Es este." (sigue solo) |
| Not seen, or not the right count | "That didn't match. Try again: wait for Now." Button "Try again" (three tries in all) | "No ha coincidido. Prueba otra vez: espera a que diga Ya." Botón "Probar otra vez" (tres intentos en total) |
| Third try failed | "That wasn't it. To be safe, nothing was sent to it. If you switched on more than one new thing, choose another." Buttons "Choose another", "Look again" | "No era este. Por seguridad, no se le ha enviado nada. Si has dado corriente a más de una cosa nueva, elige otra." Botones "Elegir otro", "Buscar otra vez" |
| A device with no switch and no button | "Type the last 4 characters of the code on it." · Button "Check" | "Escribe los 4 últimos caracteres del código que lleva." · Botón "Comprobar" |
| Which Wi-Fi | "Which Wi-Fi should it use?" · the networks it hears, strongest first, each with its signal as bars; the last one used preselected · link "My Wi-Fi isn't in the list" | "¿Qué wifi debe usar?" · las redes que oye, de más a menos señal, cada una con sus barras; la última usada ya elegida · enlace "Mi wifi no está en la lista" |
| Not in the list | "It only sees the Wi-Fi it can reach from where it is. Some routers also have a separate Wi-Fi marked “2.4 GHz”: it needs that one. If yours is hidden, type its name." Field "Wi-Fi name" · Button "Look again" | "Solo ve el wifi que le llega desde donde está. Algunos routers tienen además un wifi aparte marcado «2,4 GHz»: necesita ese. Si el tuyo está oculto, escribe su nombre." Campo "Nombre del wifi" · Botón "Buscar otra vez" |
| The password | "Password for {{network}}" · "It's usually on a sticker on your router." · "Show" · Button "Connect" | "Contraseña de {{network}}" · "Suele estar en una pegatina del router." · "Mostrar" · Botón "Conectar" |
| A kept password ([decision 3](#9-decisions-for-the-owner)) | "Use the password you typed for {{network}} earlier? Your phone will check it's you." Buttons "Use it", "Use another" | "¿Usar la contraseña que escribiste antes para {{network}}? Tu móvil comprobará que eres tú." Botones "Usarla", "Usar otra" |
| Weak signal where it is | "Your Wi-Fi is weak where it is. It may stop answering at times." (it still goes on) | "Tu wifi llega débil donde está. Puede que a veces no responda." (sigue igualmente) |
| An open network | "{{network}} has no password: anyone nearby can use it." Button "Use it anyway" | "{{network}} no tiene contraseña: cualquiera cerca puede usarla." Botón "Usarla igualmente" |
| A network it cannot use (enterprise, WEP) | "It can't use {{network}}. Choose another Wi-Fi." | "No puede usar {{network}}. Elige otro wifi." |
| Joining | "Connecting it to {{network}}…" | "Conectándolo a {{network}}…" |
| Getting it ready (steps 9 to 13) | "Getting it ready…" | "Preparándolo…" |
| What is it | "What is it?" · a name, suggested from its kind ("Light", "Plug"); for a thing with several parts, one name per part · "What does it switch?" "A light" / "Something plugged in" / "Something else" (only for a plain on/off part) · "Where is it?" the home's rooms, or a new one · Button "Done" | "¿Qué es?" · un nombre, sugerido según lo que es ("Luz", "Enchufe"); si tiene varias partes, un nombre por parte · "¿Qué enciende?" "Una luz" / "Algo enchufado" / "Otra cosa" (solo para una parte de encender y apagar) · "¿Dónde está?" las habitaciones de casa, o una nueva · Botón "Listo" |
| Done | "{{name}} is ready". Buttons "Put it on a screen", "Add another" | "{{name}} ya está listo". Botones "Ponerlo en una pantalla", "Añadir otro" |

### When it goes wrong
| What happened | English | Spanish |
|---|---|---|
| Nothing new found | "Nothing new near you". "Is the power on? Stand closer to it. It waits about 15 minutes after the power comes on: if it's been longer, switch the power off and on again." Button "Look again" | "No hay nada nuevo cerca de ti". "¿Tiene corriente? Acércate más. Espera unos 15 minutos desde que le llega la corriente: si ha pasado más, quita la corriente y vuelve a darla." Botón "Buscar otra vez" |
| It stopped waiting (locked, or the window ended mid-way) | "It stopped waiting to be set up". "Switch its power off for a few seconds and on again, then look again." | "Ha dejado de esperar a que lo configures". "Quítale la corriente unos segundos y vuelve a darla; después busca otra vez." |
| Already set up (another home, Shelly's app, a password on it) | "This one is already set up". "If it's already on your Wi-Fi, add it with Something already on your Wi-Fi. If it came from somewhere else, reset it first: {{reset}}" *(provider, per model)* | "Este ya está configurado". "Si ya está en tu wifi, añádelo con Algo que ya está en tu wifi. Si viene de otro sitio, restablécelo antes: {{reset}}" *(proveedor, según el modelo)* |
| Changed by someone (step 4 or 13) | "Someone has changed this one". "It isn't as it left the factory, so VESTA won't give it your Wi-Fi. Reset it, then set it up again: {{reset}}" *(provider)* | "Alguien ha cambiado este". "No está como salió de fábrica, así que VESTA no le dará tu wifi. Restablécelo y vuelve a configurarlo: {{reset}}" *(proveedor)* |
| Someone else put a password on it (step 12) | "Someone else put a password on it". "It was taken out of your home. Reset it, then set it up again: {{reset}}" *(provider)* | "Alguien le ha puesto una contraseña". "Se ha quitado de tu casa. Restablécelo y vuelve a configurarlo: {{reset}}" *(proveedor)* |
| A kind VESTA cannot show | "VESTA can't use this one yet". "Nothing was changed on it." | "VESTA aún no puede usar este". "No se ha cambiado nada en él." |
| Lost it (out of range, connection dropped) | "Lost the connection with it". "Move closer and try again." | "Se ha perdido la conexión". "Acércate y prueba otra vez." |
| It could not join | "It couldn't join {{network}}. Check the password and try again." (with a weak signal: "It may also be too far from your router.") | "No ha podido conectarse a {{network}}. Revisa la contraseña y prueba otra vez." (con señal débil: "También puede que esté demasiado lejos del router.") |
| Three failed passwords | "It still couldn't join {{network}}. Check the password on your router, then switch its power off and on and start again." | "Sigue sin poder conectarse a {{network}}. Revisa la contraseña en el router, quítale la corriente, vuelve a darla y empieza de nuevo." |
| Two claim to be it | "Two things nearby say they are this one". "To be safe, nothing was sent to either. Switch off anything you don't recognise, or try again later." | "Hay dos cosas cerca que dicen ser esta". "Por seguridad, no se ha enviado nada a ninguna. Apaga lo que no reconozcas o prueba más tarde." |
| On the Wi-Fi, but the home cannot find it | "It's on your Wi-Fi, but your home can't find it". "Make sure {{network}} is the Wi-Fi your home uses. Then add it with Something already on your Wi-Fi." | "Está en tu wifi, pero tu casa no lo encuentra". "Comprueba que {{network}} es el wifi que usa tu casa. Después añádelo con Algo que ya está en tu wifi." |
| Added, but its password could not be set yet | "{{name}} works, but it has no password yet". "Anything on your Wi-Fi can switch it for now." Button "Protect it" | "{{name}} funciona, pero aún no tiene contraseña". "Por ahora, cualquier cosa en tu wifi puede encenderlo o apagarlo." Botón "Protegerlo" |
| The same, later, in Things in your home | "No password yet" · Button "Protect it" | "Aún sin contraseña" · Botón "Protegerlo" |
| Someone else is adding a new thing | "Someone is adding something new right now. Try again in a few minutes." | "Alguien está añadiendo algo nuevo ahora mismo. Prueba dentro de unos minutos." |
| From away | "Do this at home, next to it." | "Hazlo en casa, a su lado." |
| Could not save | As "Connect an app" today | Como hoy en «Conectar una app» |

### What each screen calls
The routes of [`accounts.md`](accounts.md), with the additions of [section 6](#6-the-contract-what-a-driver-crate-offers):
- "Add a thing": `GET /api/v1/accounts` (each provider now says which way it adds things).
- "Something new" on a phone: `POST /api/v1/accounts/{provider}/sessions`, then the app's `radio_lend(session)` command; the session's steps by `GET …/account-sessions/{id}` about every 1.5 s, as today. The panel calls nothing: it only explains.
- Choosing, "Try again", the four characters: `POST …/answer`.
- The Wi-Fi: `POST …/wifi` with `{ network, password }` or `{ network, remembered: true }`. The latter is sent by the phone's app itself, after its own face or fingerprint check, with the `vesta-confirmed-by` header its own code sets (the page cannot set it, as for sensitive commands); until the app does that (step 5), a phone types the password every time. Refused answers come back as the same step with its error.
- Leaving the flow: the app's `radio_stop()`, then `DELETE …/{id}`. After the save this ends nothing but the screen ([section 4](#the-order-of-things)).
- "What is it": `PATCH /api/v1/devices/{id}` (name, parts' names, type, room), as "Things in your home" does.
- "Protect it": `POST /api/v1/devices/{id}/protect` (admins; runs steps 12 and 13 through the thing's provider).

## 6. The contract: what a driver crate offers
Rule 1: neither the Hub nor the frontend knows a brand. `accounts.md` solved that for "Connect an app" with a provider seam whose words and steps are data; this flow grows the same seam rather than adding a second one. Types in `vesta-core`, exported to TypeScript as today.

### A provider says how it adds things
`AccountProviderInfo` gains `way`:

| `way` | Today | The panel shows it under |
|---|---|---|
| `account` | Tuya, the made-up app | "From another app" |
| `on_network` | Shelly (find on the home network), V2C | "Something already on your Wi-Fi" |
| `new_nearby` | — | "Something new" |
| `code` | — (Matter, later) | "Something new", after "Scan the code on it" |

A driver that does several registers one provider per way (`shelly_devices` stays; `shelly_new` is added). A `new_nearby` provider also declares its **radio filter**: the vendor manufacturer ids and vendor GATT services its devices use. The filter goes to the phone's Rust layer, never to the page, and the phone applies its own rules on top ([section 2](#the-borrowed-radio)).

### The new steps
Added to `AccountStep` (wire) and `FlowStep` (seam); every word in them is the provider's `LocalizedText`, every failure a closed list.

| Step | The panel shows | Answered by |
|---|---|---|
| `nearby { title, help }` | "Do this next to it" on a screen with no radio; on one with a radio, lends it and moves on | the radio attaching (the Hub tells the flow) |
| `pick { title, options: [{ id, name, kind, closeness }] }` | a single choice, closest first | `answer` with the chosen id |
| `wait { title, help, now_after_ms?, skip? }` | a step that watches for something the person does; with `now_after_ms`, shows "Now" that long after the answer arrived, so the panel's polling adds no delay | the flow seeing it; or `skip` |
| `wifi { networks: [{ name, strength, security, usable }], remembered?, error? }` | the network list and the password ([section 5](#on-the-phone-step-by-step)) | `POST …/wifi` |
| `done { added, new: [device id], unprotected: [device id] }` | "{{name}} is ready" (or "works, but has no password yet"), and the naming screen for `new` | — |

The four characters of a label are an `ask` with a `code` input, as today. New `AccountFailure`s: `out_of_reach`, `stopped_waiting`, `already_set_up`, `changed`, `password_taken`, `not_found_on_network`, `two_claim`, `no_match` (the physical check), `no_radio`, `not_at_home`, `wifi_failed`. Older ones keep their meaning.

`AccountFlow` gains:
- `attach_radio(Arc<dyn NearbyRadio>)` and `radio_gone()`; a flow that needs a radio shows `nearby` until it has one;
- `wifi(WifiCredentials)` ([below](#the-wi-fi-seam));
- **`saved(ids) -> Box<dyn Protect>`**: called by the Hub once the entries are saved, returning the work that must finish whatever happens to the session (Shelly: steps 12 and 13). The Hub runs it in a task of its own. Today's seam ends at `finish`, after which the flow is dropped; without this hook nothing would say who protects the device.

And the entries a flow hands over may say **`replaces`**: the id of the home's entry for the same physical device (Shelly: the same Shelly id), which `Runtime` then replaces in place, keeping its presentation, instead of adding a second one. A new `DriverSetup` hook per driver gives "Protect it" its work for an existing entry (Shelly: steps 12 and 13).

### The radio seam
What the Hub gives a flow once a phone lends its radio, in `vesta-core` (brand-free; the driver speaks its protocol over it):

```rust
pub struct RadioFilter { pub manufacturer_ids: Vec<u16>, pub services: Vec<Uuid> }

#[async_trait]
pub trait NearbyRadio: Send + Sync {
    /// Advertisements and scan responses that match the provider's filter, heard for `for_`.
    async fn scan(&self, for_: Duration) -> Result<Vec<Advert>, RadioError>;
    async fn connect(&self, advert: &AdvertId) -> Result<Box<dyn GattLink>, RadioError>;
}

#[async_trait]
pub trait GattLink: Send {
    /// The largest write and read the phone negotiated, so the driver sizes its chunks.
    fn mtu(&self) -> usize;
    async fn write(&mut self, service: Uuid, characteristic: Uuid, bytes: &[u8]) -> Result<(), RadioError>;
    async fn read(&mut self, service: Uuid, characteristic: Uuid) -> Result<Vec<u8>, RadioError>;
    async fn subscribe(&mut self, service: Uuid, characteristic: Uuid) -> Result<Notifications, RadioError>;
    async fn close(self: Box<Self>);
}
```

`Advert` carries the manufacturer data and services, its signal, and an id valid within the flow; never a phone's own identifier for the device. Pairing is not in the first version's seam; if [step 0](#10-the-implementation-plan) shows it encrypts, `pair()` is added with the phone's rules for it. Everything a device sends is untrusted: a driver caps the lengths it is told (Shelly's RX control announces the answer's length; at most 64 KiB is read) and cleans names. Behind the trait, the Hub has two implementations: a phone's radio over `vesta/radio/1`, and (later) the app's own plugin when the Hub runs in the app.

### The Wi-Fi seam
The Wi-Fi is the home's, not a brand's, so the Hub owns its step, its keeping ([decision 3](#9-decisions-for-the-owner)) and its type, in one place every brand reuses:
- The flow returns `FlowStep::Wifi { networks }` with what the device heard.
- The Hub shows it, takes the answer (`POST …/wifi`, refused from away), applies the keeping rule, and calls `AccountFlow::wifi(WifiCredentials)`, which a flow without that step refuses (the default).
- `WifiCredentials { network: String, password: WifiPassword }`: `WifiPassword` has a redacting `Debug`, no `Serialize`, keeps the bytes exactly as typed, and is zeroed on drop. The flow must drop it once it has been sent (the `AccountFlow` contract, like tokens today).
- A failed join comes back as `FlowStep::Wifi { error }`; the Hub counts those apart from other refused answers, at most 3 per device.

### The contract as built (step 2)
Step 2 built the contract in `vesta-core` (`account.rs`), the Hub's side in `vesta-hub` (`accounts.rs`) and a made-up provider in `vesta-driver-sim` (`new_thing.rs`, "Demo device", offered by `vesta-hubd --dev` and `--demo-app`), so the whole flow can be walked through the API without a device, a phone or a radio. Where it differs from the design above, and why:

- **The new steps travel beside `step`, not in it.** Today's panel switches over every `AccountStep` it knows, and the panel's code is not changed before the redesign lands, so `AccountStep` keeps its variants and the session carries `new_step` (`NewStep`: `nearby`, `pick`, `wait`, `wifi`, `stopped`) next to a `step` today's panel already shows: `working` with the same title while the flow goes on, `failed` (`other`) when it stopped. The redesigned screens read `new_step`; after that the two can be one list.
- **The new failures are their own closed list**, `AddProblem` (in `stopped`, with the provider's help: how to reset this model, say), for the same reason: today's panel keeps a typed list of `AccountFailure`. They are: `nothing_near`, `stopped_waiting`, `already_set_up`, `changed`, `password_taken`, `not_supported`, `out_of_reach`, `two_claim`, `no_match`, `not_found_on_network`, `wifi_failed`, `no_radio`. "From away" and "someone else is adding something new" are refusals of the request (`403 not_at_home`, `409 one_at_a_time`), not steps.
- **The ids of what was added** are the session's `new_things`, not a field of `done` (which many tests compare whole).
- **`wifi`'s problems** are `WifiProblem`: `could_not_join`, `too_far` (could not join, and it hears that network faintly), `cannot_use`, `password_needed`. The networks are `SeenNetwork { name?, signal: weak|fair|good, security: open|protected|needs_user|old|unknown }`.
- **The Wi-Fi answer** (`POST …/wifi`, `WifiAnswer { network, password?, remembered }`, the password read straight into a `WifiPassword` and never written back out): refused from away (`403 not_at_home`) before the body is read; `422 not_asked` when the step is not the Wi-Fi; `422 invalid_request` for a name over 32 bytes, a password over 64 characters, an invisible character, or a password together with `remembered`. A kept password: only for the phone that typed it, within an hour of its last use (on both clocks; a sweep each minute drops what ran out), and only with the phone's own check in the `vesta-confirmed-by` header its app's own code sets after the prompt, never a field the page could send (`403 not_confirmed` without it; the panel never keeps one); `422 nothing_kept` otherwise. A typed password is kept only once the device is in the home, never when it could not join, and a kept one that could not join is forgotten (not when the device hears that network faintly). Three passwords that did not work end the flow (`stopped`, `wifi_failed`): the Hub counts one that the flow says failed, that the flow refused after taking it, or that was followed by another before the device was saved, so a flow that never reports a failure still takes at most three.
- **The session of something new** is the starter's alone: anyone else gets `404 gone` (as for an id that does not exist), every request but cancelling is refused from away (`403 not_at_home`), the panel starts none (`403 use_a_phone`), two phones starting at once get one slot, one left by a removed (or demoted) phone frees it, other sign-ins never push it out, and it lasts at most 20 minutes. A flow the Hub ends for any reason before its devices are saved is told (`cancel`) first. Work a flow leaves after saving (`saved`) runs in the Hub's own set of tasks, at most 15 minutes, and ends with the Hub.
- **The seam** (`AccountFlow`): `pick(id)` (a chosen option; refused like an answer), `wifi(WifiCredentials)`, `attach_radio(Arc<dyn NearbyRadio>)` and `radio_gone()`, `saved(&[AddedDevice]) -> Option<Box<dyn AfterSaving>>` (the Hub runs it in a task of its own; `AddedDevice` is the id the flow asked for and the one it has in the home), and `cancel()` (called before a flow that handed nothing over is dropped: cancelled, idle, replaced, pushed out; Matter's rollback). `AccountProvider::radio_filter()`; `vesta-drivers` passes it through.
- **The radio seam** is as above, with `subscribe` (notifications) already in, for Matter's commissioning over Bluetooth; `GattUuid` is a 128-bit value.
- **Not built yet, and why:**
  - The "protection pending" mark, `POST /api/v1/devices/{id}/protect` and `replaces`: their first user is Shelly's flow (step 4), which will add them with the driver that needs them.
  - The Hub's own `NearbyRadio`: a phone's radio over the link is step 3.

What it leaves open for Matter's "shared from another app with its number" ([`matter.md`](matter.md), section 9), on purpose:
- **The ways** are there: `code` and `shared` (both refused from away, like `new_nearby`).
- **Recognising a code** is not: the Hub does not parse codes, and nothing yet asks the providers which recognises one. Matter's driver adds `AccountProvider::recognises(code)` (default no) and a route that starts the first provider that claims it.
- **The code step** is not either: a `device_code` input kind would break today's panel's typed list of input kinds, so it is a `NewStep` of its own (typed, or read by the phone's scanner), added with its first user.
- **Matter's outcomes** (`wrong_code`, `window_closed`, `device_full`, `cant_verify`, `refused_by_device`, `needs_thread_hub`) join `AddProblem` with its driver, and "Add anyway?" with the settings PIN becomes a `NewStep` with a PIN check in the Hub.
- **Already there for it:** several things from one code (`new_things` is a list), named progress (`working` titles), rollback (`cancel`), Thread's credentials as a sibling of the Wi-Fi step (not built), and `subscribe` on the radio.
- **Taken by Matter's driver** (`matter.md`, step 3): the `shared` way, which the panel may start too (it needs no radio, only the number typed); `device_full`, `cant_verify`, `failed_check`, `lock_not_verified`, `wrong_clock` and `refused_by_device` joined `AddProblem`; `cancel` takes VESTA off a device not saved. The code is still an `ask`, and "Add anyway?" still waits for its step.

### The borrowed radio as built (step 3)
**Where it lives.** `vesta-link`'s `radio` module holds the protocol (`vesta/radio/1`) and both ends of it:
- the home's end (`radio::home`, built with `hub`): the `NearbyRadio` a flow uses, speaking the protocol;
- the phone's end (`radio::phone`, built with `client`, so iOS has it too): `lend()`, and the `Radio`/`RadioLink` traits the app implements over its Bluetooth plugin in step 5.

The plan put the Hub's own implementation of `NearbyRadio` in `vesta-hub`. It lives in the link instead, beside its other end. The Hub wraps it in one that checks the phone on every operation (`accounts/radio.rs`).

`vesta-core` gains:
- `LentRadio`: what the link hands the Hub.
- `RadioLease`: the Hub keeps it for as long as the flow may use the radio, and dropping it closes the phone's connection.
- `PhoneLink::take_radios`.
- `GattUuid::is_standard`: assigned by the Bluetooth SIG, under the Base UUID.

**The home's side.**
- **Where it is offered.** Only the home's endpoint on the home network offers the protocol. The endpoint for away has only `vesta/api/1`, and its gate refuses the radio as well; a test tries it through the relay.
- **The gate.** It asks for a paired phone with the admin role, and every path a direct one on the home network, as for pairing. A phone that fails gets `HOME_ONLY` or `NOT_ADMIN`. Being paired and an admin are checked again when the connection is served. From then on, the home network is watched by the rule every connection on that endpoint has: the connection is cut once none of its paths is on the home network.
- **One lending per phone.** A new one replaces the old. It is cut off when the phone leaves the home network, and closed when the phone is removed.
- **Binding it to a flow.**
  - The phone names the session in its `hello`, within 5 s.
  - The Hub binds the radio only to an open session of something new, started by that phone, whose provider has a filter, comparing the id in constant time. Otherwise the phone hears `NOT_LENT`.
  - The phone narrows to the provider's filter.
  - Every operation the flow asks first checks that the phone is still an admin of the home and the session still there; otherwise it is `gone`.
- **What the flow hears.**
  - `attach_radio`, and `radio_gone` when the phone stops.
  - When a newer radio replaces an older one, `radio_gone` comes first.
  - The lending ends with the session, because its lease goes with the flow.

**The phone's rules, in the link,** so every app inherits them:

| Rule | How |
|---|---|
| Only at home, on a direct path | Home-network addresses only; an endpoint without relays; every path checked once connected (`NotAtHome` otherwise) |
| Vendor devices only | The filter must name 1 to 8 manufacturer ids or vendor services: a vendor's own 128-bit ones, or 16-bit ones the Bluetooth SIG gave a member company or a standards body (`0xFC00` to `0xFFFF`; Matter's `0xFFF6` among them), never a profile the SIG specifies (`0x1800` to `0x18FF`). It must never name the company of a platform people carry (Microsoft, Apple, Samsung, Google), whose advertisements are people's own phones, computers and earbuds; that is a floor, not a list of vendors. A filter asking for more ends the lending (`OUTSIDE_RULES`). Whose devices the phone listens for should be named on its screen (step 6) |
| Only what the filter names | A scan's answer carries only the filter's manufacturer data and services: at most 64 advertisements, strongest first, under ids of the lending's own, never the phone's handle for a device |
| Short scans | At most 30 s, whatever the home asks |
| One device at a time, never a standard one | Only one heard in this lending. A device that **advertises** a profile beyond Generic Access, Generic Attribute and Device Information (a keyboard's `0x1812`, say) is never connected to. One that offers one once connected is let go at once |
| Only the filter's characteristics | Only those the device offers in the filter's services, at most 512 bytes each way, each subscribed to once |
| No pairing | There is no operation for it. The `Radio` trait requires the platform's code never to pair or bond, and to refuse instead of letting the system ask |
| Bounded | At most 2,000 operations and 15 minutes, then the lending ends (`TooMany`, `TimeUp`). An app can only narrow these, and scans are capped at 30 s. Shelly's framing takes several operations per request, so the design's "a few hundred" was too few |
| Only while the person is in the flow | The app stops it (`Lending::stop`, or dropping it) when the person leaves the flow, locks the phone or switches apps (step 5). Stopping and the time limit are watched around everything, writing included: a home that stops reading cannot keep the phone lending or the device connected. Frames go through one writer, so nothing cancelled halfway cuts one |
| Never logged | Bytes travel as base64 and appear in no `Debug`; only kinds, sizes and outcomes are logged. Tests read both sides' logs |

**Tests.**
- `crates/vesta-link/tests/radio.rs`, on loopback, with a real home and phone and a pretend Bluetooth that passes on everything it hears:
  - the rules on a real flow;
  - the phone stopping;
  - a flow the Hub does not take;
  - a member's phone;
  - a phone removed while lending.
- The same file has a rogue home speaking the protocol by hand. It asks for:
  - a standard service in the filter;
  - Apple's company id in the filter;
  - everything while it reads none of the answers, then is stopped, or runs out of time;
  - a device never heard;
  - a standard service of the device;
  - 600 bytes;
  - a link that is not the open one;
  - a second device;
  - too many operations;
  - too long.
- `host/gate_tests.rs`: the radio through the relay never gets in.
- `vesta-hub`'s accounts tests:
  - only the starter's own flow gets the radio, and other phones, members, unknown sessions and sessions that take no radio are refused;
  - operations stop once the phone is removed;
  - the flow hears the phone stop;
  - the lending ends with the session.

**Not yet:**
- the app's side (`radio_lend`, `radio_stop`, the Bluetooth plugin): built for Android in [step 5](#the-phones-radio-as-built-step-5-android), iOS later;
- a flow that uses the radio (Shelly's: step 4);
- the wall tablet's own Bluetooth (later).

### Shelly's flow as built (step 4a)
Step 4 is in two pull requests, as the coordinator decided: 4a, then 4b.

**4a** is steps 1 to 9 of [section 4](#the-order-of-things), in `vesta-driver-shelly`'s `new_device`. Its README, "Something new", describes each piece. It has:
- the advertisement's blocks;
- RPC over Bluetooth;
- the set-up closed list;
- the near part and the flow, in the words of [section 5](#5-what-it-looks-like);
- a pretend radio over pretend devices out of their box;
- `examples/shelly_probe.rs`, the probe of step 0.

It is **not offered**: no provider list has it. It hands over the entry the way the search does, still without a password. That is why it waits for 4b.

**4b** adds:
- the entry saved first, with the home's password and "protection pending";
- `replaces`;
- `Protect` in `saved` (the `auth_en` check, `SetAuth`, access point and Bluetooth RPC off, the check again);
- "Protect it" (`POST /api/v1/devices/{id}/protect`);
- `mock_shelly --new`;
- the whole flow through a real Hub;
- offering it.

**Found while building it:** Shelly's own pages disagree on which of two UUIDs is TX control. The driver follows the knowledge base, whose assignment matches what the UUIDs spell, tries the other once, and keeps whichever worked; the probe says which. The advertisement's byte order is not stated at all. Both are added to [Unverified](#unverified-without-real-hardware).

**After the adversarial review of 4a** (two High findings, both about a pretend device passing the check before the password):
- **The physical check reads the device at the same pace until a fixed end** and decides only then. Before, it stopped early once the count was seen, which told a pretend device its count was right.
  - Now the count is 2 to 5, "Now" falls anywhere from 3 to 11 s, and the first flip must come within 2 s of it.
  - A guessing impostor passes one try at most 1 time in 16, about 18 % over the three tries decision 6 allows. That is the figure for "stops an impostor that has to guess".
  - **For the owner:** a stronger form, a "Now" for each flip (three, each with its own 2 s window), would bring it to 1 in 64 per try or less, at the cost of a slower check.
- **The label check is chosen by the device's model**, never by what a device reports having. It holds only because its id, its reported address and its advertisement must agree, and no other advertisement may claim that address, both when it is chosen and by a fresh scan just before the password. The label is not a secret.
- **Finding it on the home network** takes only a device answering with the id and address seen over Bluetooth, no password, and `provision: confirmed`. It looks at the address it reported if that is private or link-local; this is not checked against the Hub's own subnet. It also looks among at most 16 announced devices at such addresses. A device already in the home is refused before anything is sent (4b will replace it instead).
- **A second look at the fixes** found that a pretend meter could still pass the label check. It claimed an address of its own that ended like the real one's, which is all the label shows. Now:
  - two advertisements sharing the last two bytes are both refused;
  - the label check needs the address in the advertisement;
  - a device whose advertised and reported addresses differ gets "VESTA can't use this one yet", not "two claim it", because whether a real device's advertisement carries the address it reports is not verified;
  - a flip is timed from when its reading was asked.

  **The 1 in 16 figure is for the switch and button check.** The label check holds only while the real device advertises its address nearby.
- **The rest:**
  - only the set-up list can be sent (`BleRpc::call` takes a `Setup`), and never the protection of 4b over Bluetooth;
  - each request has 20 s in all;
  - the cloud is read back off before the password;
  - the device is let go on every stop;
  - the probe asks on the terminal with echo off and saves the certificate outside the repository.
- **Still not checked from "As it left the factory":** its cloud server, its Bluetooth settings and an installed certificate. Their factory values come from the probe first.

### Shelly's protection as built (step 4b)
- **The seam.** `AfterSaving::run` is given a `SavedDevices` by the Hub. It can change the driver settings of, or remove, the entries its flow added, and only while each is as the work last left it. One the household took out, edited, or whose id went to another device is refused, and `still_there` lets the work ask before anything that cannot be taken back. The runtime's `replace_driver_config` is the same build, save, swap as "change settings", so the name, room, parts and screens stay.
- **Saved first** with a password the home makes, marked `protection_pending`.
- **The work after saving** does steps 12 to 14:
  - nothing is sent when the entry was taken out meanwhile;
  - a device already holding the home's password (a run before got that far) goes on, and counts as nobody else's;
  - `SetAuth` (`ha1` only, in the clear to a device without HTTPS), proven;
  - access point and Bluetooth RPC off and read back;
  - the factory check again, with its password, its cloud still off;
  - the mark cleared.

  Someone else's password, or a change found, removes the entry. Not reached: the mark stays.
- **`replaces` is not built.** A device whose Shelly id the home already has is "already set up" before anything is sent. The review showed that "its old entry's device no longer answers" is no evidence of a reset: a device merely off, or one without a password, would lose its entry to a pretend one. Taking the place needs:
  - positive evidence (the only one announcing that id on the home network, the old address no longer having it);
  - the household's own "yes, that is the hall light" on a screen.

  Both are designed with the screens.
- **Not built yet:**
  - `replaces` (above);
  - "Protect it" (`POST /api/v1/devices/{id}/protect`, through the thing's driver) for an entry whose protection did not finish;
  - `mock_shelly --new`;
  - the whole flow through a real Hub;
  - offering the provider.

  They come with the phone's radio (step 5) and the screens. Today's panel would list it as an app to connect and could not start it.

### The phone's radio as built (step 5, Android)
**Compiled, not run on a phone.** The Kotlin compiles into the app's debug APK, the Rust lints for Android, and the tests below pass; nothing has touched a real phone's Bluetooth, and nothing can be felt on the emulator. The [Unverified](#unverified-without-real-hardware) list says what a phone must show (items 21 to 23).

**The page's two commands** (`apps/tauri/src-tauri/src/phone/radio.rs`), granted on Android only:
- `phone_radio_lend(home, session, ask)`:
  - Android's own question first with `ask`, when Bluetooth may not be used yet;
  - then the link's `radio::lend` with this phone's key for that home;
  - the answer is plain (`RadioLend`, exported to the page): lent, ask, refused, off, unavailable, not at home, not taken, busy, unreachable, or stopped (the app left the screen while the home was taking it).
- `phone_radio_stop`: stops lending, and answers once the device is let go.

One lending at a time: a new one lets the last go first. It also stops when the flow ends (the home hangs up), when the app leaves the screen, and when a bond starts with one of its devices. A stop that arrives while the phone's question is open, or while the home is taking it, stops that lending too. Not on Android: "unavailable".

**The Bluetooth itself** (the phone plugin: `Radio.kt`, its rules in `RadioRules.kt`), called from Rust only, never from the page:
- **A numbered lending.** Each lending opens with a number. Every operation names it, and one for a lending that has ended is refused, wherever it was queued. That is checked again, under the radio's lock, where a scan or a connection starts.
- **Permissions without location.**
  - Android 12 and later: `BLUETOOTH_SCAN` with `neverForLocation`, and `BLUETOOTH_CONNECT`.
  - Android 11 and older: `BLUETOOTH`, `BLUETOOTH_ADMIN` and `ACCESS_FINE_LOCATION`, each capped at API 30, as Android's "Bluetooth permissions" page says. Those phones cannot scan without it.
  - Bluetooth is not required: a phone without it installs and works the same.
  - The wall tablet's build declares the same permissions, because the phone plugin is in every build. It never asks for them there, as with the camera today.

  The merged manifest of the built APK was read to confirm all of this.
- **Never pairs.**
  - A device the phone is already bonded with is refused.
  - So is one that offers a standard profile beyond the generic ones (a keyboard's, a battery's), on this side too.
  - An operation that fails for want of authentication, authorization or encryption (GATT 5, 8 and 15, and 137, Android's own code for a failed authentication, which its documentation does not list) is refused and the device let go.
  - A bond starting with the device, however it started, lets the device go. It is checked before and after every operation.
  - While a lending is open, Android's bond broadcast ends it for any device connected during it, even one already let go. The receiver stays for as long as the app runs, and it is exported, because "Broadcasts overview" says a not-exported one never hears Bluetooth's. Only the system sends that broadcast, and a forged one could only end a lending.
  - What it cannot do: undo a bond. Android's pairing prompt takes the screen, which ends the lending. If the person then taps "Pair", the bond completes after the lending: the app only notes it in the phone's log. Android offers apps no way to remove a bond; only the phone's Bluetooth settings do ([Unverified](#unverified-without-real-hardware), item 21).
- **The link's limits again, on its own side:**
  - one device at a time;
  - at most 512 bytes an operation;
  - scans of at most 30 s, filtered by the flow's ids and services on Android's side too;
  - scans keep at most 256 devices, a stronger one taking the place of the weakest when full, and answer at most 64, the strongest first. The link now gives ids only to the ones it answers. A crowd of made-up devices nearby, louder than the real one, can still hide it from the list: it can stop the flow, never more;
  - 10 s for each step, after which the device is let go. A callback from an earlier connection is ignored, so a late answer cannot answer the next operation;
  - 45 s at most for any call from Rust, and every call is answered whatever goes wrong.
- **Only while on screen.** When Android pauses the app (another app, the phone locked), the lending ends there and then. The operation under way is answered at once, any scan ends, the device is let go, and Rust stops lending. Nothing more is done for that lending, even when the app is back.
- **Never logged:** only operation kinds, sizes and counts. Android's handle for a device (its address) stays on the phone; the link gives the home ids of its own.

**Tests:**
- `RadioRules` on the JVM (`reader-tests`, CI's Kotlin job): standard UUIDs told from vendor ones, the pairing statuses, bond states, the scan filter, sizes and times.
- The plugin's answers read as the Kotlin side writes them.
- The app on a real home on loopback:
  - lent to the flow it names, then stopped by the page, and the home hears it;
  - stopped while the home was taking it;
  - a new one letting the last go;
  - a home that does not take it;
  - Bluetooth not allowed yet, and a stop during the phone's question: the home hears nothing.
- The link: a crowd of 300 made-up devices cannot push out the ids just answered.
- The permission lists: the radio's commands on Android only.

**Not yet:**
- notifications (`subscribe`): refused on Android for now, because no flow uses them (Shelly's framing reads);
- iOS: CoreBluetooth in the plugin's Swift, the same rules, and `NSBluetoothAlwaysUsageDescription` in `Info.ios.plist`. Until then the commands answer "unavailable" there, as on a computer;
- the screens that call the commands (step 6). They should say "If your phone asks to pair, tap Cancel" while the radio is lent. A lending that a bond ended reaches the page only as "the radio is gone" so far.

### A "scan the code on the device" flow, later
No Matter design here; what the shape leaves room for:
- **The code.** A `code` provider's first step is an `ask` whose input is a new kind, `device_code`: on a phone the app's own scanner reads it (the one that reads the panel's code today), anywhere else it is typed (Matter's manual code is digits). It reaches the flow as an answer, redacted like every answer.
- **The radio.** Matter commissioning talks over Bluetooth through GATT (its own service) with write and indicate: the same `GattLink`, with `subscribe`. The commissioner (a Matter controller library in the Hub) holds the fabric; the phone stays a radio.
- **The network.** A Matter device on Wi-Fi needs the same Wi-Fi step; one on Thread needs the home's Thread credentials instead, which would be a sibling of `wifi`, owned by the Hub the same way.
- **What it would not reuse:** the physical check. The code is the proof.

## 7. Threat model

| Who | Wants | What stops them | What is left |
|---|---|---|---|
| **Someone nearby listening during set-up** (a Bluetooth sniffer in range) | The Wi-Fi password | One request per attempt, at most 3, within the device's window; the device's password never crosses Bluetooth | **The Wi-Fi password and the network's name, each time it is sent.** Shelly's documented way in has the same exposure ([decision 2](#9-decisions-for-the-owner)). Pairing, if a real device shows it encrypts, would remove it later |
| **Someone nearby who changes a waiting device** (during its open window, before or during the flow) | A lasting way in that VESTA's password does not close (MQTT, an outbound WebSocket, a default configuration, a planted certificate, a Matter network) and, through it, the Wi-Fi password from a backup later | The factory-state check before the password and again after the device is protected, with the access point and Bluetooth RPC closed in between ([section 4](#as-it-left-the-factory)); a changed device is refused and reset | Whatever the device does not report (a certificate, until hardware shows how it is reported), and anything changed in the device's firmware itself |
| **A device that pretends to be a new Shelly** to be handed the password | The Wi-Fi password | The physical check with a random count and moment, unseen on the radio, three tries; two claimants stop everything; after joining, the device must appear on the home network with the id it claimed | A relay (connected to the real one, re-advertising it) passes the check; it gains what the listener gains. If the password went to an impostor, the device never appears: "your home can't find it" says something is wrong, not that the password may be gone |
| **Someone on the home network in the middle** at steps 9 to 12 (answering for the device's address, or relaying it) | The device's `ha1` and a certificate pin of theirs | The id must match; the address the device reported over Bluetooth is asked first; HTTPS where the device has it | An active attacker on the home network at that minute who relays the real device gets `ha1` (as good as the password) and VESTA's pin on their key, and can stay in the middle unseen. Someone who only listens gets `ha1` on devices without HTTPS. Both need to be on the home network already |
| **A guest or a member** starting the flow | Add a thing; learn the Wi-Fi password | Every route is for admins only (`403 not_allowed`); `vesta/radio/1` only from admin phones; the role looked up on every request and every radio operation | — |
| **The panel left unattended** (the tablet) | Add a device of theirs; learn the Wi-Fi password | The first version's tablet panel has no radio and starts no session | — |
| **A client used as the wall panel** (the iPad in the headless topology), or any admin phone left unlocked | Reuse the password an installer typed earlier, for a device of theirs | (b) of decision 3: a kept password is reused only after that phone's face or fingerprint check (or the PIN); everything else needs the password typed | Seeing the names of nearby networks (the device's scan) |
| **A stolen admin phone** | The same | The same check; removing the phone ends everything it could do | Someone with the phone and its owner's face or finger, within the hour, at home |
| **The home itself** (compromised, a bug, or a fake home a phone was tricked into joining) | Use admins' phones as radios for something else nearby | The phone's own rules: only in the flow on screen, only at home over a direct connection it sees itself, vendor devices only, nothing standard (HID refused), no pairing, size and count limits | Advertisements of vendor devices near the phone while the person is in the flow (the home knows where the phone is anyway); a vendor device whose Bluetooth is open to anyone (an older Shelly), which the home could talk to while the flow is on screen. A compromised Hub already holds the home |
| **Shelly's cloud** | Learn about the home | Cloud off before the device ever joins ([decision 5](#9-decisions-for-the-owner)) | With cloud left on: the device's presence and use, as with Shelly's app |
| **Logs, bug reports and the phone's own records** | The Wi-Fi or device password | Redacted types; radio payloads never logged in Rust, Kotlin or Swift; a test reads the Hub's and the phone's logs; the field stays a password field | Android's "Bluetooth HCI snoop log" if the phone's owner turned it on; a core dump of the Hub (on Linux, the Hub asks not to be dumped) |
| **Another app on the phone** | Read the radio's traffic | The operating system's separation of apps (not checked here) | — |

Out of scope: a device that is malicious by design (any device on the Wi-Fi learns its password; the household chose to install it), a compromised phone operating system, and Shelly's firmware itself.

## 8. Testing without hardware, and what to buy

### What the mock needs
The crate's pretend device (`src/mock.rs`) answers HTTP and the WebSocket on loopback. The new-device side needs a pretend radio, built from the same documentation and reusing the same RPC handling:
- **`PretendRadio`** (feature `mock`), implementing `NearbyRadio`: advertisements and scan responses with Allterco's id, the flags block (RPC on; locked) and a MAC; a GATT service with the three characteristics and Shelly's length framing; the RPC answered by the mock device's own handlers.
- **The provisioning state machine** on a test clock: `pending` for 15 minutes then `locked`; `got ip` → `confirmed` for 5 minutes → `complete`, after which Bluetooth RPC is refused; a power cycle.
- **Wi-Fi:** a configurable `WiFi.Scan` list (with a hidden network and an unknown security value); `WiFi.SetConfig` with the right password starts the existing pretend device on loopback after a delay and announces it on the loopback interface (as `mock_shelly` does), with the same id; a wrong one leaves it `connecting`.
- **Inputs:** a script that flips `input:0` (the person's switch) or the plug's output (its button), on cue or at the wrong time.
- **Variants:** locked; already set up (Wi-Fi configured and connected; a password on it); a failed earlier attempt (Wi-Fi configured, not connected); a kind VESTA cannot show; old firmware (no `provision` field); **each planted change** of [section 4](#as-it-left-the-factory) (MQTT, outbound WebSocket, `sta1`, an access-point password, a script, a webhook, a schedule, a key, a default configuration, a Matter network), planted before the flow and planted mid-flow; **an impostor** that copies the id, and one that guesses the flips; a password set by someone else between the save and `SetAuth`; a device that joins but never appears on the network, or reports an address outside the Hub's network; a device that redirects to HTTPS with a self-signed certificate, and one whose certificate changes; a device that was reset and is set up again (its entry replaced); a radio that drops mid-flow; a Hub restarted between the save and `SetAuth` ("Protect it").
- **A made-up "new thing" provider** in `vesta-driver-sim` with a pretend radio and no brand, so the panel's screens can be built and tried in the development loop (`vesta-hubd --dev`) without any device or phone.
- **The link's radio connection** on loopback (two endpoints in one test, as `vesta-link`'s tests do): the phone's rules (a filter outside the vendor rule, a standard service, a pairing request, an op over the limit, a request from away, a non-admin key, a phone that did not start the session), and the logs of both sides read for the password. The whole flow from `vesta-drivers` with a real Hub, as `tests/shelly_hub.rs` does for the existing search.
- **The phone's plugin:** its state machine and its rules kept apart from Android's classes, tested with a fake GATT in plain Kotlin (as `reader-tests` does for the code reader), with its log captured.

What none of that can tell: how a real device answers, how its radio behaves, and whether a real phone's Bluetooth does what the plugin assumes. The list is [Unverified without hardware](#unverified-without-real-hardware), and [step 0](#10-the-implementation-plan) answers it first.

### What to buy
For the owner, to check what the mock cannot. Each is one device, and the last one is a tool:
1. **A Shelly 1PM Gen4.** The case the owner asked for: wired behind a wall switch, a switch input for the physical check, the newest firmware, probably from the factory with 2.0.0 or later (the HTTPS question, secure provisioning, pairing during the window), a Matter label to read. Bought new, not second-hand.
2. **A Shelly Plug S Gen3.** No wiring: every check except the wall switch can be done on a desk; a button for the physical check; and possibly older factory firmware than the Gen4, so the other side of the HTTPS question.
3. **For the 1PM on a bench:** a cord with a plug, a lamp holder and a bulb, a wall switch and a small enclosure, wired by someone qualified to do it.
4. **A Bluetooth sniffer:** a Nordic nRF52840 USB dongle with Nordic's free "nRF Sniffer for Bluetooth LE" and Wireshark. It answers decision 2's question (does the Wi-Fi password cross in clear, and does pairing during the window encrypt it), on the owner's own network and devices only.

The phones and the tablet the owner already has are enough: one Android phone, the iPhone, the wall tablet. A Mac with Bluetooth runs step 0's probe.

## 9. Decisions for the owner
In the order they block the work. Each has a recommendation and its cost.

1. **Who does the near part first.** **Recommended: an admin's VESTA app (phone or iPad) lends its Bluetooth, and the home's driver does the talking.** Cost: a household needs a phone (or the iPad) added as an admin to add something new; the Wi-Fi password crosses the encrypted link to the home and back; the home can ask an admin's phone to talk to nearby vendor devices while the flow is on its screen. Not recommended first: the wall tablet's own Bluetooth (the device may be out of its reach, and the person is at the device, not the panel), planned as a second step; a Linux Hub's Bluetooth (rarely present, and such homes have an iPad anyway); joining the device's access point (takes the home or the phone off its network).
2. **The Wi-Fi password over Bluetooth during set-up.** **Recommended: accept that it crosses a few metres of Bluetooth once per attempt (at most 3 per device), unencrypted, as Shelly documents for setting a device up, with the checks and limits of [section 3](#what-protects-it-on-the-last-few-metres); add pairing later only if step 0's sniffer shows it encrypts.** Cost: someone with a sniffer in range at that moment can read the Wi-Fi password; pairing, if added, leaves an entry in the phone's Bluetooth list. The alternative is to wait for Matter for new devices: protected by the code on the device, but a much larger piece of work, and only for Matter-capable models.
3. **Keeping the Wi-Fi password for the next device.** **Recommended: (b), in the home's memory only, for the phone that typed it, for an hour after its last use, reused only after that phone's face or fingerprint check.** Cost: the check each time; someone with that phone and its owner's face or finger, within the hour, at home, could have the password sent to a device of theirs. Not recommended: (a) typing it every time; (c) keeping it on disk, used with the settings PIN (a new copy at rest, in backups of the home folder).
4. **A password on every device VESTA sets up.** **Recommended: yes, made and kept by the home, shown to nobody.** Cost: Shelly's app, Home Assistant or anything else cannot use the device on the home network without a reset (or decision 8); nobody can update it (decision 9); losing the home's folder means resetting every such device (decision 10). Not recommended: no password (anything on the Wi-Fi can switch it, and read the Wi-Fi password back from its backups); a password the household chooses and types (one more thing to type and to forget, and nothing gained against the costs above if it is forgotten).
5. **Shelly's cloud on devices VESTA sets up.** **Recommended: off, set before the device ever joins.** Cost: Shelly's app cannot reach it from away without a reset. Not recommended: leaving it as the device ships.
6. **The check that the device is the one in front of the person.** **Recommended: flip the wall switch wired to it (or press its button) a number of times the screen chooses, when it says "Now", before the Wi-Fi password is sent; three tries; the last four characters of its label typed only for devices with neither.** Cost: one more step, a little odd ("flip it three times when it says Now"); it stops impostors that must guess, not a prepared relay; the label fallback depends on labels nobody has checked yet. Not recommended: choosing from the list only (closest first), which a pretend device nearby can win; a yes/no question about the label, which anyone answers "yes".
7. **Who may add something new.** **Recommended: admins, with no settings PIN, as "Connect an app"; a kept Wi-Fi password only after the phone's own check (decision 3).** Cost: anyone with an admin's unlocked phone can put a device of theirs on the home's Wi-Fi if they know its password. Not recommended: the PIN every time.
8. **Removing a thing VESTA set up.** **Recommended: offer, at removal, to take its password off first ("Remove and unlock it"), so Shelly's app or another system can use it again without a reset.** Cost: removal stops being "nothing is sent to the device" ([`capabilities.md`](capabilities.md)) for that choice. A later step, not in the first version.
9. **Firmware updates of devices VESTA set up.** **Recommended: accept for now that such a device keeps the firmware it came with, and make "updates from the panel" the next design after this one.** Cost: until then it misses Shelly's fixes, security fixes included, because its page needs a password nobody knows and its cloud is off; a reset and Shelly's app is the only way to update it. Not recommended: leaving the cloud on and no password so Shelly's app can update it (undoes decisions 4 and 5); showing the device's password to the household (the API never shows device secrets).
10. **Losing the home's folder.** **Recommended: accept for now, and make a copy of the home (its folder, device passwords included, protected) a design of its own before households rely on this.** Cost: until then, if the tablet breaks or its storage is wiped, every device VESTA set up must be reset on the device itself, which for a device in a wall box may mean opening it, and set up again. Not recommended now: deriving every device's password from a recovery code the household keeps on paper (survives losing the Hub, but one code then opens every device, and it must be kept somewhere safe); no device passwords (decision 4).
11. **The words.** **Recommended: the sentences of [section 5](#5-what-it-looks-like), as drafted.** Cost: "When the screen says Now, flip the wall switch {{count}} times" asks for an unusual gesture and assumes the person did the wiring; the panel's "Do this next to it, with your phone" sends people to their phones.

Decided here (say if not):
- the phone lends its radio; the brand stays in the driver; the radio only on the home network, only from the admin phone that started the flow, only while it is on screen, under the phone's own rules;
- everything that carries the Wi-Fi password is refused from away;
- the network list comes from the device's own scan, and the password is sent exactly as typed;
- the factory-state check before the password and again after protection; a changed device is refused, never "repaired";
- the home's password for the device is saved before the device is told it, never crosses Bluetooth, and its protection finishes whatever happens to the screen ("Protect it" otherwise);
- the access point and Bluetooth RPC switched off by VESTA on every firmware, and read back;
- the device's HTTPS certificate is pinned when it is added, and a pinned device is never spoken to over plain HTTP; a reset device set up again replaces its entry (the way to a new pin);
- a device VESTA cannot show is never put on the Wi-Fi;
- one "Something new" at a time per home; the panel starts none;
- at most 3 Wi-Fi passwords per device;
- every Gen2+ firmware is accepted; no minimum version;
- no firmware updates.

## Decisions taken by the owner (2026-12-01)
The owner read the eleven decisions of [section 9](#9-decisions-for-the-owner) and answered: **all as recommended** ("todas las recomendadas"). The costs stand as they were put to him there. The sentences of section 5 are accepted as drafted; he will read them again on a real screen.

1. **The near part:** an admin's VESTA app (phone or iPad) lends its Bluetooth; the home's driver does the talking. The wall tablet's own Bluetooth later.
2. **The Wi-Fi password over Bluetooth:** accepted, once per attempt (at most 3), unencrypted as Shelly documents set-up; pairing added later only if the sniffer shows it encrypts.
3. **Keeping it:** in the home's memory only, for the phone that typed it, for an hour after its last use, reused only after that phone's face or fingerprint check.
4. **A password on every device VESTA sets up:** yes, made and kept by the home, shown to nobody.
5. **Shelly's cloud:** off, set before the device ever joins.
6. **Is it this one:** the wall switch (or its button) flipped a number of times the screen chooses, on "Now"; three tries; the label's last four characters only for devices with neither.
7. **Who:** admins, no settings PIN; a kept password only after the phone's own check.
8. **Removing:** "Remove and unlock it" offered at removal, in a later step.
9. **Firmware updates:** none for now; "updates from the panel" is the next design.
10. **Losing the home's folder:** accepted for now; a copy of the home is to be designed (by someone else) before households rely on this. What this design needs from it is [below](#what-it-needs-from-a-copy-of-the-home).
11. **The words:** section 5 as drafted.

### What it needs from a copy of the home
- The passwords VESTA makes for devices, and the HTTPS keys it pins (step 1), are in the device entries of `config.json`: a copy must hold them, protected like them, or every such device needs a reset after the Hub is lost.
- The Wi-Fi password is never on disk (decision 3): nothing to copy, and a copy must not add one.
- Nothing in `state/` is needed for these devices.

## 10. The implementation plan
Each is one pull request with its tests, against pretend devices and radios only; nothing talks to a real device, Shelly's cloud or any service from tests or CI. The screens wait for the interface's redesign, which is under way.

0. **The hardware check, with the owner's own devices, before anything is built on Bluetooth.** A small probe in the Shelly crate (`examples/shelly_probe.rs`, Bluetooth through a desktop library on the Mac, outside every product build) that reads a new device over Bluetooth and over the home network, prints what [Unverified](#unverified-without-real-hardware) asks (advertisements, scan response, `provision`, a factory device's whole configuration, whether a redirect to HTTPS covers `/rpc` and the WebSocket, what the certificate names, the input's status as the switch is flipped), and with a typed confirmation sends one `WiFi.SetConfig` to the owner's own network, with the sniffer recording. Run by the owner with the [list above](#what-to-buy). Its answers go into the driver's README; decision 2 is settled with them. Steps 3 to 5 are reshaped by what it finds.
1. **The Shelly driver speaks HTTPS** ([section 1](#found-while-writing-this-new-devices-may-speak-only-https)). Needed whatever is decided here: a device bought today may need it. `https://` and `wss://` when a device redirects; the certificate's public key pinned in its entry when it is added (the existing search too) and checked on every connection, never falling back to plain HTTP once pinned; the mock with an HTTPS mode and a self-signed certificate. Touches only `crates/drivers/vesta-driver-shelly`.
2. **The contract and a made-up provider.** `vesta-core`: `way`, the new steps and failures, `RadioFilter`, `NearbyRadio`/`GattLink`, `WifiCredentials`/`WifiPassword` (redacted, zeroed, exact), `saved` and `Protect`, `replaces`; TypeScript types regenerated. `vesta-hub`: the `…/wifi` route and "Something new" sessions refused from away, sessions that remember who started them, one `new_nearby` session at a time, the Wi-Fi keeping of decision 3 tied to the phone's own check, the task that runs `saved` past the session, replacing an entry in place, `POST /api/v1/devices/{id}/protect` and the "protection pending" mark. `vesta-driver-sim`: the brand-free made-up "new thing" with a pretend radio, offered by `vesta-hubd --dev`. Tests: every step through the API, refusals, from away, the password in no answer and no log, a session dropped right after the save still protecting.
3. **The borrowed radio over the link.** `vesta-link`: `vesta/radio/1` on the home-network endpoint only, admin keys only, bound to a session and its starter, payloads never logged; on the phone's side a `Radio` trait the app implements, with **the phone's rules enforced in the link crate's client** (vendor-only filter, no standard services, no pairing, direct path only, limits), so every app inherits them. `vesta-hub`: the second `NearbyRadio` implementation. Tests on loopback, including a home that asks for something outside the rules.
4. **Shelly's "something new"**, in two pull requests: 4a (steps 1 to 9, the pretend radio, the probe; not offered) and 4b (the hand-over and protection; offered). `shelly_new` over `NearbyRadio`: the Bluetooth framing with the length cap, the set-up closed list and its test, provisioning states, the factory-state check, the physical check, Wi-Fi joining and its limits, the hand-over of [section 4](#the-order-of-things) (save first; then `Protect`: the `auth_en` check, `SetAuth`, access point and Bluetooth RPC off, the check again), `replaces` by Shelly id; `PretendRadio` and every variant of [section 8](#what-the-mock-needs); `mock_shelly --new`; `tests/shelly_hub.rs` grows the whole flow.
5. **The phone's radio.** A new plugin, `apps/tauri/plugins/radio` (its own Android manifest: `BLUETOOTH_SCAN` with `neverForLocation`, `BLUETOOTH_CONNECT`, location only up to Android 11), Kotlin over `BluetoothLeScanner` (active scanning) and `BluetoothGatt`, registered in both builds; the app's Rust side connecting it to `vesta/radio/1` with `radio_lend` and `radio_stop`, and the existing face or fingerprint check for a kept password. iOS (CoreBluetooth, `NSBluetoothAlwaysUsageDescription` in `Info.ios.plist` and its strings) once the redesign has landed, since those files are open in it. Kotlin tests with a fake GATT and the log captured; Android clippy and APK; emulator checks only for what an emulator can show (permissions, no radio).
6. **The screens** of [section 5](#5-what-it-looks-like), on the redesigned interface: the panel's "Do this next to it", the phone's flow, naming, "No password yet" and "Protect it" in "Things in your home". The password field stays a password field when shown, with autofill off. Built against step 2's made-up provider.
7. **The owner's real test**: a 1PM Gen4 and a Plug S Gen3 from their boxes to "ready", with an Android phone and the iPhone; the sniffer on the set-up; a device planted with an MQTT setting before the flow, refused; every remaining line of [Unverified](#unverified-without-real-hardware) answered in the driver's README.
8. **Later, each with its own design:** updates from the panel (decision 9); a copy of the home (decision 10); the wall tablet's own Bluetooth ("Set it up from here"); pairing during set-up if step 0 shows it encrypts; Android's Companion Device Manager as the chooser; "Remove and unlock it" (decision 8); Matter's "scan the code on it".

## Alternatives, and why not
| | What it is | Why not |
|---|---|---|
| **The household uses Shelly's app first, then "Something already on your Wi-Fi"** | Today's way | It is what the owner asked to remove: another app, an account offered at every step, and the persona lost in it |
| **Brand code on the phone** | The phone runs Shelly's set-up and hands the id to the home | Drivers are hub-only; iOS never compiles them; every brand and fix waits for a phone release ([section 2](#phone-does-the-whole-near-part-or-phone-lends-its-radio)) |
| **The device's access point, from the phone** | Join `Shelly…`, send the Wi-Fi over HTTP(S) | A system prompt to join a network; the phone leaves the home's Wi-Fi and its link mid-flow; plain HTTP on an open network for most firmware; no better proof of the device |
| **The Hub joins the access point** | The home does it itself | Takes the home off its own network for the whole set-up |
| **The phone puts the password into the frame itself** | The home sends a frame with a placeholder; the phone fills it in, so the home never holds the password | The phone would have to know where a brand's frame keeps it and how its length is written: brand knowledge again, for a secret the home already outranks (it holds every device's password) |
| **Switching the relay to prove the device** | "Did it click?" | A relay may drive something other than a lamp; VESTA never switches what the installer has not named ([section 4](#before-the-password-is-the-person-looking-at-this-device)) |
| **`SetAuth` over Bluetooth, before the device joins** | No moment where the device is on the Wi-Fi without a password | `ha1` would cross the same unencrypted Bluetooth as the Wi-Fi password, and a device told a password before the home has saved it (the flow fails after, the session drops) would be locked to everyone but a reset |
| **Trusting the device's "cloud key"** | Check the token Shelly signs against the published key | It proves someone once had a real Shelly's token, which anyone can copy, not that this device holds it |
| **A separate Wi-Fi for things** | The household makes an IoT network for devices | The persona cannot; the Hub must be on both; a router feature many homes lack. Nothing here prevents a household that has one from choosing it in the list |

## Adversarial review
Before hand-in, a separate reviewer was given this document, `AGENTS.md`, `accounts.md`, `pairing.md`, `capabilities.md`, `away-from-home.md`, the seam's and the Shelly driver's code, and the Shelly, Android and Apple pages this document cites, and told to break it, the Wi-Fi password's path above all. It changed nothing. Every finding was checked against the code and the sources before it was answered; the document above is the revised one.
- **What it found sound:**
  - brands stay data (rule 1), and no forbidden word is in the English or Spanish sentences (rule 9);
  - saving before telling the device the password; keeping the device's password off unpaired Bluetooth; a random 32-byte password, which makes guessing from digest answers useless;
  - never switching the relay to identify a device; the network list from the device's own scan; never preselecting the strongest network;
  - every Shelly, Android and Apple fact it checked (the windows and states, the locked beacon, `enhanced_security` and the redirect's wording, pairing since 2.0.0, the GATT UUIDs and framing, `WiFi.Scan`'s values, `SetAuth`, backups holding Wi-Fi passwords, the firmware freeze, the changelog's dates, the Matter components, and the platform pages);
  - admins only on every accounts route; neither the Hub nor the link logs request bodies.
- **What it found wrong:** two high findings and thirteen others. The design changed for each, except where the answer says otherwise.

| # | Severity | Finding | Answer |
|---|---|---|---|
| 1 | High | **A device changed during its open window passes every check.** Restoring a backup, installing a default configuration, an MQTT broker or an outbound WebSocket (neither covered by the device's password), scripts, webhooks, `sta1`, an access-point password with the range extender: all possible without a password, none caught by step 2, some surviving VESTA's password and even a reset, and the device's backups (Wi-Fi passwords) reachable through MQTT later | **Confirmed in the documentation** ("Sys": restore and default configuration "not gated"; "Authentication": MQTT and outbound WebSocket not protected). The factory-state check before the password and again after protection, with the access point and Bluetooth RPC closed in between ([section 4](#as-it-left-the-factory)); a changed device is refused; the long reset that clears a default configuration; the mock plants each change |
| 2 | High | **The physical check could be faked**: an impostor sees the polling start and reports a change a few seconds later; "Try again" was unlimited; the label fallback was a yes/no question showing the expected characters | **Agreed.** A random count and a random "Now" that nothing on the radio reveals, no change allowed before it, three tries; the label's characters typed, only for devices with neither switch nor button; decision 6 says it stops guessing impostors, not prepared ones |
| 3 | Medium | **The iPad on the wall is an admin phone with a radio**, so "the panel has no radio" was wrong for the headless topology, and a kept password could be reused by anyone at the wall within the hour | **Confirmed** ([`pairing.md`](pairing.md): an iPad wall panel is a phone). A kept password is reused only after that phone's face or fingerprint check (or the PIN); the threat rows and decisions 3 and 7 rewritten |
| 4 | Medium | **The filter does not bound the radio against a compromised or fake home**, since the home sends it; pairing could leave bonds (possibly a keyboard) on the phone; "pair first" would have bonded before the physical check | **Agreed.** Rules the phone enforces whatever the home asks (in the flow on screen, at home over a direct path it sees itself, vendor ids or services only, nothing standard, HID refused, no pairing in the first version, limits), in the link crate so every app inherits them; the filter's real role stated; Companion Device Manager noted for later |
| 5 | Medium | **Pinning on first use and "only its hash"**: `ha1` is as good as the password; an active attacker on the home network at that minute gets it and VESTA's pin; a certificate can be planted during the window; no way to pin again | **Agreed.** The threat row now says so; "only `ha1`, as good as the password"; never plain HTTP once pinned; planted certificates in the factory-state check (how a device reports them goes to Unverified); a reset device set up again replaces its entry, which is the way to a new pin |
| 6 | Medium | **Failures after the save leave devices silently unprotected**: the session can be dropped between the save and `SetAuth`; the seam ends at `finish`, so nothing says who protects it; someone else's `SetAuth` in between would read as "no password yet"; "Something already on your Wi-Fi" never sets one | **Confirmed in the seam** (`accounts.md`: the flow is dropped once the hand-over ends). `saved` returns work the Hub finishes in its own task; a "protection pending" mark and "Protect it", also for devices added from the Wi-Fi; `auth_en` read again right before `SetAuth`, and a device someone else protected is taken out |
| 7 | Medium | **Relying on the device to close its access point and Bluetooth**: an access point with a password never closes, `confirmed` leaves both open for 5 minutes after VESTA's password, and whether the password covers Bluetooth RPC is not documented | **Agreed.** Both closed by VESTA on every firmware right after `SetAuth`, and read back; the question added to Unverified |
| 8 | Medium | **Pairing was called undocumented**, while `BLE.StartPairing` documents a route | **Agreed in part.** The route is documented for use outside the window; whether it works inside it, and with LE Secure Connections, is not. Step 0 measures it; the first version does not pair ([section 3](#what-protects-it-on-the-last-few-metres), decision 2) |
| 9 | Medium | **Decisions not shown to the owner**: no firmware updates ever (page needs the password, cloud off); losing the Hub means resetting every device, possibly inside a wall box; no minimum firmware; and decision 3(c)'s "out of the system's backups" had nothing behind it | **Agreed.** Decisions 9 and 10 added; "every Gen2+ firmware accepted" listed as decided here (VESTA closes the access point and Bluetooth itself); 3(c) corrected, and the backup question recorded [below](#found-while-answering-the-review-the-wall-tablets-backups) |
| 10 | Medium | **The plan built on hardware questions before answering them**, and missed several of the fixes above and Android 11's "location off" screen | **Agreed.** Step 0, a hardware check with the owner's devices and the sniffer, before anything Bluetooth is built; the missing pieces added to steps 2 to 6; the "Location" screen added (that older phones need location on to scan is from platform knowledge, to confirm in step 5) |
| 11 | Low | **The password could still reach the Hub from away**: `POST …/wifi` travels on `vesta/api/1`, which the endpoint for away accepts | **Confirmed in the code** (`auth.rs`: `Phone { away }` exists; `accounts.rs` checks only the role). `…/wifi` and "Something new" sessions refused from away, with a test |
| 12 | Low | **Leaks on the phone**: a JavaScript string cannot be zeroed; today's secret field turns into plain text when shown (a keyboard may learn it); autofill; Kotlin's log; Android's HCI snoop log; copies in buffers; core dumps; and the panel trims answers, while a Wi-Fi password may start or end with spaces | **Confirmed in the code** (`AccountFlow.tsx`: `type` switches to `text`; `logic.ts`: `cleanAnswer` trims). The field stays a password field, autofill off, the password sent exactly as typed, `Zeroizing` frames, Kotlin's log in the test, `PR_SET_DUMPABLE` on Linux; what VESTA cannot control is now said ([section 3](#never-in-the-api-a-log-or-the-panels-state)) |
| 13 | Low | **Robustness**: a reset device got a second entry while the old one kept failing (and set off the device's guessing protection); a failed password made the next try "already set up"; device data was trusted (lengths, names, the reported address); a signal threshold favoured a loud impostor; polling the whole status over a borrowed radio is too slow; the panel's session could hold the only slot | **Agreed.** `replaces`; `provision: pending` decides (older firmware: configured but not connected is offered again); at most 3 passwords; a 64 KiB cap, names cleaned, the address checked to be on the Hub's network; sort, never drop; one component's status, `mtu()` in the seam; the panel starts no session |
| 14 | Low | **Claims to correct**: the "cloud key" is a (weak) signal; a wrong password is a notification, not a state; manufacturer data is "in scan response"; "a few metres" against "tens of metres"; Matter's code is also on the device's page; the access point's password contradicts itself between two pages | **Agreed;** each corrected where it is said |
| 15 | Low | **Words**: "check the wall panel is on the same Wi-Fi" is wrong for a headless Hub; no way to type a hidden network; no rule for an unknown security value (WPA3) | **Agreed.** "Make sure {{network}} is the Wi-Fi your home uses"; "My Wi-Fi isn't in the list" with a name field; unknown values offered with a password field |

### Found while answering the review: the wall tablet's backups
The app declares no backup rule (`apps/tauri/src-tauri/gen/android/app/src/main/AndroidManifest.xml` has no `allowBackup` or `dataExtractionRules`, and nothing in the plugins adds one). Whether Android's own backup then copies the home's folder on the wall tablet (device passwords and keys in `config.json`, the Hub's key) off the tablet is **not verified** here, and it predates this design. It matters to decisions 3 and 10, and it is worth its own check: a pull request that states, and tests, what the app lets Android back up.

## Unverified without real hardware
A first real device must confirm (step 0 asks most of it), and the driver's README will carry the answers:
1. **HTTPS:** that a device from the factory with 2.0.0 or later redirects `POST /rpc` and the WebSocket to HTTPS, what it answers (status, `Location`), whether `wss://` works with digest, what its certificate names (the id? the address?), whether that certificate survives an update and a reset, and how a device reports a certificate a user installed.
2. **Bluetooth RPC framing** as Shelly's knowledge base describes it, with Android's and iOS's write sizes, and whether RX control notifies or must be read.
3. **The set-up window:** that a new device advertises with Allterco's id (in the scan response), whether it carries a MAC block and a name, the flags (RPC on; locked), and that `provision` moves as documented.
4. **Pairing during the window:** whether `BLE.StartPairing` and bonding work then, with LE Secure Connections or legacy pairing, and whether the link is then encrypted (the sniffer).
5. **Whether the Wi-Fi password crosses in clear** during set-up without pairing (the sniffer), which is what decision 2 assumes.
6. **`WiFi.Scan` and `WiFi.SetConfig` over Bluetooth** during `pending`, how a wrong password shows (states and whether notifications reach a Bluetooth client), how long joining takes, how a 2.4 GHz-only device lists a dual-band router, and what security value a WPA3 network shows.
7. **What a factory-fresh device's configuration holds**, model by model (scripts, keys, webhooks, MQTT, the cloud server), so the factory-state check never refuses a fresh device.
8. **`Cloud.SetConfig` before joining**: accepted, and the device then never connects to Shelly's cloud.
9. **`Shelly.SetAuth` over the home network right after joining**, that `GetDeviceInfo` still answers without the password, and **whether the password then also covers Bluetooth RPC**.
10. **Closing the access point and Bluetooth RPC** with the device's password during `confirmed`, and that they stay closed.
11. **The physical check:** how quickly flips show in `input:0` (or the output) over Bluetooth, whether fast flips are missed, and that a plug's button changes its output.
12. **Labels:** what is printed on the device and its box (a MAC, the id, a QR code, the Matter code), for the fallback check.
13. **The reset** of each model bought (button, time, power sequence, the long one that clears a default configuration), for the "already set up" and "changed" messages.
14. **The default input mode** of a new 1PM, which is what keeps the wall switch working without VESTA.
15. **Range:** from a phone to a device inside a wall box, and from the device to the router, as `WiFi.Scan` reports it.
16. **Phones:** that Android's `neverForLocation` does not hide Shelly's advertisements ("some BLE beacons are filtered"), that Android and iOS scan actively and deliver the scan response, and that older Android phones need location switched on to scan.
17. **Which standard services a Shelly offers once connected.** The phone lets go of a device that offers any standard service but Generic Access, Generic Attribute and Device Information. If a model offers another (Battery, say), the list grows, with the probe's output as evidence.
18. **Whether Shelly's RPC characteristics are encrypted during the set-up window.** If they are, Android shows its pairing prompt on the first read; the plugin must refuse that and not let the system pair.
19. **How many radio operations one set-up takes** with the MTU each phone negotiates. 2,000 is an estimate from Shelly's framing.
20. **Which characteristic takes the request's length**:
    - the knowledge base names `…5f74-785f63746c5f` TX control, and the BLU TRV's API page `…5f72-785f63746c5f`;
    - the advertisement's byte order is not stated anywhere;
    - neither is whether a pause is needed between the length and the request.

    The driver's README, unverified 31 to 36, has these, with how the probe answers each.
21. **Android's pairing prompt.** A device that answers "insufficient authentication" may make Android's own Bluetooth start pairing, and show its prompt, before the app hears anything. The step-5 review said Android's source retries such an operation with authentication; that was not checked here. The plugin ends the lending as soon as a bond starts and never accepts one. Only a real phone shows:
    - whether the prompt flashes up;
    - whether letting go leaves no bond behind;
    - what happens if the person taps "Pair" in that moment.
22. **The phone's radio on a real phone, end to end:**
    - Android 12 and later ask nothing about location;
    - older ones ask for location, and need it switched on;
    - a scan filtered by a manufacturer id with empty data hears every device of that id (Android's documentation does not say);
    - the MTU each phone gets;
    - writes with response within the 10 s each step allows;
    - a scan ending, and the device let go, when the phone is locked or the person switches apps.
23. **How often Android lets an app start a scan.** It is known to quietly return nothing to an app that starts scans too often; this is not in Android's documentation. The Shelly flow scans twice per device, seconds apart. Someone tapping "try again" quickly might see "nothing near".

## Sources: what was verified and where
Read on 2026-12-01. Nothing was sent to any Shelly device or service; documentation was read on the web.
- **Shelly Gen2+ API documentation**, <https://shelly-api-docs.shelly.cloud/gen2/>:
  - the introduction: Gen2+ devices "support Bluetooth Low Energy feature which makes the task of provisioning much easier";
  - ComponentsAndServices → **Sys**, "Secure provisioning" (since 1.7.5): the 15-minute and 5-minute windows, `pending`/`confirmed`/`complete`/`locked`, "Once an AP password has been set, it cannot be changed back to empty", the locked beacon (bit 5 of the flags block), battery devices; "Enhanced Security" (since 2.0.0: HTTPS certificates from "Shelly's internal PKI" and the HTTP to HTTPS redirect on devices from the factory with 2.0.0+, permanent); "Backup operations and provisioning state" (backups hold "Wi-Fi passwords", gated until `complete`; restore and default configuration "not gated"; `/backup.zip` behind digest when a password is set); "Default configuration" (re-applied after a factory reset; "A default configuration cannot disable the physical reset"; the 30-second hold that clears it); `default_config.exists`;
  - ComponentsAndServices → **BLE**: "RPC over Bluetooth requires pairing for all devices (except during the initial setup window)", "Provisioning Integration" (no pairing in `pending` and `confirmed`), "Just Works", 20 bonds, `rpc.enable`, `BLE.StartPairing`, `BLE.DeletePairedDevice`;
  - ComponentsAndServices → **WiFi**: `ap` (SSID defaults to the device id; "Default is open network"; its password "set to null to restore default"), `sta` and `sta1`, the range extender, the password write-only, `WiFi.Scan` and its `auth` values, `WiFi.GetStatus`'s states, the reconnection after `WiFi.SetConfig`, the `sta_connect_fail` notification; examples at `192.168.33.1`;
  - ComponentsAndServices → **Shelly**: `Shelly.GetConfig`, `Shelly.GetDeviceInfo` (`id`, `mac`, `auth_en`, `auth_domain`, `provision`, the cloud key and its published public key), `Shelly.SetAuth` (`admin`, realm the id, `ha1`), `Shelly.FactoryReset`, `Shelly.ResetWiFiConfig`;
  - ComponentsAndServices → **Cloud** (`enable`), **Matter** (`Matter.GetSetupCode`, "standard Matter sticker", the codes from the device's web interface, `num_fabrics`), **Script**, **Webhook**, **Schedule**, **KVS** (their `List` methods), **Mqtt** and **Ws** (their configuration), and the device pages for the 1PM Gen3, Plug S Gen3 and 1PM Gen4 (their components: Bluetooth, Matter, Zigbee on Gen4);
  - General → **Authentication** (what is protected and what is not: MQTT, UART, outbound WebSocket, `Shelly.GetDeviceInfo`; `ha1`; nonces and brute-force protection in 2.0.0), **RPC Channels**, **mDNS**, **Setting up HTTPS** ("Devices that were updated to firmware 2.0.0+ … serve only plain HTTP by default"; port 80 "will redirect all requests to HTTPS when enhanced_security is enabled"; a mismatched certificate and key fall back to plain HTTP; removing a user's certificate restores the factory one), **Firmware Update Policy** (the Gen2 devices frozen at 1.7.x), and the **changelog** (1.7.5 on 2026-03-12 "Introduce Secure provisioning"; 2.0.0 on 2026-07-13, its "Security" list; 2.2.0 and 2.2.1 on the renamed ids);
  - the BLU devices' "Common features" page (`docs-ble/common`): manufacturer data "in scan response" with Allterco's id `0x0BA9`, its blocks (flags, MAC, model) and flag bits. It documents Shelly's battery sensors; that Gen2+ devices use the same blocks is confirmed by the Sys page only for the flags block.
- **Shelly Knowledge Base**, "Communicating with Shelly Devices via Bluetooth Low Energy (BLE) Using RPC" (`kb.shelly.cloud`): the GATT service and characteristics' UUIDs, the 4-byte big-endian length on TX control, the chunked reads, the frames.
- **Android developers:** "Bluetooth permissions" (`BLUETOOTH_SCAN`, `neverForLocation` and the filtered beacons, `BLUETOOTH_CONNECT`, location on Android 11 and lower, `maxSdkVersion` 30 for the old ones, the Companion Device Manager); "Broadcasts overview" (a `RECEIVER_NOT_EXPORTED` receiver gets "some system broadcasts … but not broadcasts from the highly privileged apps", Bluetooth named among them); `BluetoothGatt` (`GATT_INSUFFICIENT_AUTHENTICATION` 5, `_AUTHORIZATION` 8, `_ENCRYPTION` 15; `BLUETOOTH_CONNECT` for its operations); "Wi-Fi permissions" (`NEARBY_WIFI_DEVICES`; scans still need location); `WifiInfo` (the SSID needs the same permissions as scan results); `WifiConfiguration.preSharedKey` ("just a `*`"); `WifiManager.getConfiguredNetworks` (empty for apps, Device Owner exempt); "Wi-Fi Network Request API" (`WifiNetworkSpecifier`: a dialog, no internet).
- **Apple developer documentation:** `NEHotspotNetwork.fetchCurrent` (the entitlement, and location access, a hotspot configuration, a VPN or DNS settings); `NSBluetoothAlwaysUsageDescription`; `CBPeer.identifier` (a UUID the system assigns); `NEHotspotConfigurationManager` (the person's approval).
- **This repository:** the Shelly driver (`src/http.rs`, `src/account.rs`, its README), `crates/vesta-core/src/account.rs`, `crates/vesta-hub/src/auth.rs`, `web/src/accounts/` (`AccountFlow.tsx`, `logic.ts`), the app's Android manifest and plugins (`apps/tauri/plugins/panel`, `apps/tauri/plugins/phone`: no Bluetooth today), `accounts.md`, `pairing.md`, `invitations.md`, `capabilities.md`, `local-session.md`, `away-from-home.md`.

Not verified here: macOS's and Linux's rules for reading the current network's name and for Bluetooth from a background service (BlueZ's D-Bus policy); whether Shelly's own app uses Bluetooth or the access point; what the radio sees through walls; that older Android phones need location switched on to scan.
