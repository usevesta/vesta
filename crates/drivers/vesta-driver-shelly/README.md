# vesta-driver-shelly

VESTA driver for **Shelly** devices of the current generations (**Gen2 and later**: Plus, Pro,
Gen3, Gen4), over their local RPC API, and for the **Shelly BLU** battery sensors (door/window,
motion, temperature and humidity) that those devices hear over Bluetooth: [no other hub to
buy](#battery-sensors-shelly-blu). It is the only crate in VESTA that knows the brand: the Hub
and the wall panel see plain endpoints (`switch`, `light`, `window_covering`, `meter`, `sensor`)
with standard capabilities (see `docs/architecture/capabilities.md`).

Everything runs on the home network: no Shelly account, no cloud, no internet. The household adds
its devices from the wall panel (Settings → "Connect an app" → **Shelly**), which finds them on
the home network. Devices that left the factory with firmware 2.0.0 or later answer only over
**HTTPS**; the driver speaks it to them, to the key each one showed when it was added and to no
other ([HTTPS](#https-factory-firmware-200-and-later)).

Enabled with the `shelly` feature of `vesta-drivers` (on in `vesta-hubd` and in the app's `hub`
feature). Config key: `"driver": "shelly"`.

> **Tested against mocked devices only.** There was no Shelly device to try it on. Everything
> here follows Shelly's published API documentation (pages below) and is checked against a pretend
> device built from that documentation's own examples. [What a first real device must
> confirm](#unverified-without-real-hardware) is listed at the end.

## What the household gets

| Shelly component | Typical devices | Endpoint type | Shows | Can do |
|---|---|---|---|---|
| `switch` | Plus 1, Plus 1PM, Plus/Pro 2PM, Pro 4PM, plugs | `switch` (`outlet` for plugs) | on/off; power, voltage, current where it measures them | on, off, toggle |
| `light` | dimmers (Plus Wall Dimmer, Pro Dimmer, Dimmer Gen3/Gen4) | `light` | on/off, brightness; power where measured | on, off, toggle, brightness (switches it on, like Matter's *MoveToLevelWithOnOff*), with a transition |
| `cover` | Plus 2PM / Pro 2PM / Pro Dual Cover in cover mode | `window_covering` (`shutter`) | moving up, down or stopped; the position **only when the device is calibrated**; power | open, close, stop; go to a position only when calibrated |
| `em` | Pro 3EM (three-phase profile), 3EM Gen3 | `meter` (`grid`) | total power of the three phases, energy taken and returned | — |
| `em1` | Pro EM, EM Gen3, Pro 3EM (single-phase profile) | `meter`, one per channel (`grid` for channel 0, `load` for the others) | power, voltage, current, energy taken and returned | — |
| `pm1` | Plus PM Mini | `meter` (`load`) | power, voltage, current | — |
| `bthomedevice` + `bthomesensor` | a Shelly BLU sensor heard by a Pro, Gen3 or Gen4 device | `sensor`, a thing of its own ([below](#battery-sensors-shelly-blu)) | open or closed, movement, temperature, humidity, battery | — |

A device with one part has one endpoint, `main` (a plug, a dimmer); otherwise each part is
`<type>_<id>` (`switch_0` … `switch_3` on a Pro 4PM; `switch_0`, `em1_0`, `em1_1` on a Pro EM).

Meter roles are defaults: where a clamp sits is the installer's to say (`endpoints.<id>.role` in
`config.json`, `capabilities.md`). A three-phase meter is **one** endpoint, the total: VESTA's
model has no phases, and three `grid` meters would read as three connections to the grid.

Not shown yet (listed as "not supported yet" when found): colour and white-tone lights (`cct`,
`rgb`, `rgbw`), Wi-Fi sensors (`temperature`, `humidity`, battery devices that sleep), inputs and
buttons, BLU buttons and remotes (their presses), a BLU sensor's light level and tilt (no
capability yet: [what it would take](../../../docs/architecture/capabilities.md#not-modelled-yet-button-presses-light-and-tilt)),
the BLU TRV and the BLU Gateway Gen3 (its own `BluTrv` components). Gen1 devices speak another
API and are not looked for. Inputs, scripts, schedules, webhooks and the device's own settings are
out of scope.

## Adding devices from the panel

`ShellyDevices` (`src/account.rs`) is an `AccountProvider` with nothing to sign in to:

1. **"Looking for Shelly devices in your home…"** for about 5 s: it listens for devices announcing
   `_shelly._tcp` by multicast DNS, then asks each one who it is (`Shelly.GetDeviceInfo`, which
   answers without a password) and what it has (`Shelly.GetStatus`, `Shelly.GetConfig` for the
   names given in the Shelly app). At most 64 devices, 8 at a time, 3 s per request. A device
   that answers plain HTTP with a redirect to HTTPS is met there instead: one handshake notes the
   key it shows, and every request after it goes to that key only ([first
   contact](#the-first-contact-trust-on-first-use)).
2. **A password, only if needed.** When a device that is not in the home yet has a password, the
   panel asks for it once ("Some of them have a password"). It is tried on every such device and
   accepted when it opens at least one; devices with another password are left out this time, and
   the help says to do it again for them.
3. **The list**: each device as **ready**, **already here** (its Shelly id is in the home; shown
   with the home's name for it) or **not supported yet** (none of its parts is one this driver
   shows). Sorted by name. Devices that announce themselves but do not answer are not listed.
4. The chosen ones become ordinary `config.json` entries: the parts the device reported, its id,
   its address, its password if it has one, for a device that asked for HTTPS its key and port
   (`https`), the names of its parts (devices with several), and `outlet` as the type of a plug's
   relay. Ids come from the names (`desk_lamp`, `desk_lamp_2`, …).

The provider is registered in `vesta-drivers` behind `own_devices_only`, so it only ever sees the
home's Shelly entries. The Hub offers it only where what is added is saved (`vesta-hubd --home` or
`--config`, and the app), like every real app; a new home offers it in the first run's "Bring in
your things" step too (`docs/architecture/first-run.md`).

## Config

```json
{
  "id": "kitchen_box",
  "name": "Kitchen box",
  "room": "kitchen",
  "driver": "shelly",
  "config": {
    "host": "192.0.2.21",
    "device_id": "shellypro4pm-000000000001",
    "password": "<only in the Hub's own config.json>",
    "components": [
      { "type": "switch", "id": 0, "power": true },
      { "type": "switch", "id": 1, "power": true }
    ]
  },
  "endpoints": { "switch_1": { "name": "Extractor fan" } }
}
```

| Key | Default | Meaning |
|---|---|---|
| `host` | (required) | IPv4 address or host name, optionally `:port`. No scheme, no path. |
| `device_id` | — | The device's own id (`shellyplus1pm-…`, in its app and in every answer). With it, only this device is ever controlled (a different one at the address is refused) and VESTA can follow it to a new address. Finding it from the panel always sets it. |
| `password` | — | The device's password (user `admin`), when it has one. A secret, see below. |
| `https` | — | The device asked for HTTPS when it was added: `{ "public_key_sha256": "<base64>", "port"?: 443 }`, the SHA-256 of its certificate's public key and its HTTPS port. With it, every request goes over HTTPS to that key only, never plain HTTP. Written by the panel's search; not a secret. See [HTTPS](#https-factory-firmware-200-and-later). |
| `components` | (required) | The parts shown, as the device reported them when it was added: `{ "type": "switch" \| "light", "id", "power"? }`, `{ "type": "cover", "id", "position"?, "power"? }`, `{ "type": "em" \| "em1" \| "pm1", "id" }`. `power`: it measures power; `position`: the cover is calibrated. At most 16. |
| `read_only` | `false` | Monitoring only: no switch, no brightness slider, no command is ever sent. Not allowed with a cover (its buttons cannot be hidden yet). |
| `push` | `true` | Listen to the device's push channel. `false`: read it every `poll_interval_ms`. |
| `poll_interval_ms` | 5000 | Between readings while the push channel is down, 1000–60000. |
| `request_timeout_ms` | 3000 | Per request, 200–4000 (below the Hub's 5 s command timeout). |
| `rediscover` | `true` | Follow the device to a new address (needs `device_id`). |
| `protection_pending` | `false` | Set up by VESTA and saved with its `password`, which the device has not been given yet. Until then, it asks for none. Not a secret; cleared once it is protected ("Something new"). |

The hub learns what a device can do before the driver has talked to it, so `components` are
written down once, when the device is added (as a Tuya device's data points are). A device that
changes later (a cover calibrated after it was added, a relay switched to cover mode) is shown as
it was added; removing it from the home and finding it again picks up the change.

## How it reads the device

- **Push first.** The driver opens the device's WebSocket (`ws://<device>/rpc`, or
  `wss://<device>/rpc` for a device with `https`), sends
  `Shelly.GetStatus` (the documented way to start receiving notifications: "at least one request
  frame with valid `src`"), and lays every `NotifyStatus` over the status it knows. Every 30 s it
  asks for the full status again on the same channel: that both corrects anything missed and
  proves the channel still works. No answer within the request timeout: the channel is closed.
- **Polling as the fallback.** Without the channel (it cannot be opened, it closed, or `"push":
  false`), the driver reads `Shelly.GetStatus` over HTTP every `poll_interval_ms` and tries the
  channel again after 5 s, then 10, 20, … up to 5 minutes.
- **Commands confirm with a fresh reading.** After a command the driver asks for the full status
  (on the channel, or over HTTP) and answers the Hub once it is published, so the screen shows the
  new state before the command counts as done.
- **Availability is honest.** Three failed readings in a row (a few seconds after a device with
  an open push channel goes quiet, at most about half a minute otherwise) and the device is
  reported as not responding (the Hub shows its widgets as unavailable, never a stale "on"); commands are refused
  (`offline`) until it answers again, and everything is published afresh when it does. An answer
  from a device with another id counts as a failure, and nothing is sent to it.
- **A new address.** After a minute without answers (and at most every 10 minutes), the driver
  listens for `_shelly._tcp` announcements for 4 s, asks the devices heard who they are, and
  follows its own (same `device_id`). A device with `https` is asked over HTTPS to its key only:
  something that claims its id with another key, or over plain HTTP, is not followed.

One WebSocket per device, one HTTP request at a time per device. Shelly allows six simultaneous
non-persistent RPC channels; VESTA uses one, and the device's own app and web page keep working.

## What it sends: a closed list

`rpc::Request` is every request VESTA sends; a test asserts the list and that none of it
reboots, updates, calibrates or resets counters. Only the four requests that pair a Bluetooth
sensor change a device's own settings, and only the panel's pairing (`src/blu/pairing.rs`) builds
them (the compiler enforces it, and a test reads every other source file of the crate). HTTPS
changes how they travel, not what they are: the same requests, over HTTPS to devices with
`https`. A redirect is never followed: it only tells that the device asks for HTTPS
(`src/http.rs`).

| Request | When |
|---|---|
| `Shelly.GetDeviceInfo` | identify a device (finding it, following it to a new address) |
| `Shelly.GetStatus` | read it (push channel and polling) |
| `Shelly.GetConfig` | read the names of a device and its parts, once, when it is found |
| `Shelly.GetComponents { offset, include: ["config"], dynamic_only: true }` | which Bluetooth sensor each `bthomedevice` / `bthomesensor` component is: when a device that hears sensors is found, when its driver starts, and again only when its settings change (`sys.cfg_rev`) or an unknown one appears (at most once a minute) |
| `Switch.Set { id, on }`, `Switch.Toggle { id }` | on, off, toggle |
| `Light.Set { id, on?, brightness?, transition_duration? }`, `Light.Toggle { id }` | on, off, toggle, brightness |
| `Cover.Open { id }`, `Cover.Close { id }`, `Cover.Stop { id }` | open, close, stop |
| `Cover.GoToPosition { id, pos }` | a position, only on a calibrated cover |
| `BTHome.StartDeviceDiscovery { duration }` | pairing: a device of the home looks for sensors nearby for 30 s, when the household asks to add one ("Connect an app" → "Shelly BLU") |
| `BTHome.AddDevice { config: { addr } }` | pairing: the sensor the household chose, with the device that hears it best |
| `BTHomeDevice.GetKnownObjects { id }` | pairing: which values the sensor has sent (reads only) |
| `BTHome.AddSensor { config: { addr, obj_id, idx } }` | pairing: each value VESTA shows (open or closed, movement, temperature, humidity) |
| `BTHome.DeleteDevice { id }` | pairing: undoes VESTA's own pairing that stopped before the sensor could report anything; never any other sensor |

Never sent: `*.SetConfig` (so no power limits, no auto-off, no input modes), `Cover.Calibrate`,
`*.ResetCounters`, `Shelly.SetAuth`, `Shelly.Reboot`, `Shelly.Update`, `Shelly.FactoryReset`,
scripts, schedules, webhooks, nothing else of `BTHome.*`, `BTHomeDevice.*` or `BTHomeSensor.*`
(no sensor is renamed, given a key, or removed unless VESTA's own pairing of it stopped halfway),
and nothing of `BTHomeControl.*` or `BLE.*`. The device's protections (overpower, overtemperature, the cover's
obstruction and safety-switch handling) keep working as they do without VESTA (AGENTS.md rule 7),
and so do its buttons, wall switches and app.

## Passwords

A device with "restrict access" set in the Shelly app protects every request except
`Shelly.GetDeviceInfo`. The driver signs in the documented way (`src/digest.rs`): HTTP digest
authentication with SHA-256 (RFC 7616), user `admin`, realm = the device's id; over HTTP the
`Authorization` header with `ha2 = SHA256("POST:/rpc")`, over the WebSocket an `auth` object in the
request frame with `ha2 = SHA256("dummy_method:dummy_uri")`. The last nonce is reused with a count
that goes up (firmware 2.0.0 and later); a refusal brings a new challenge and **one** retry, never
more (the device slows down repeated wrong passwords). The computation is checked against RFC
7616's own SHA-256 example.

The password is the household's secret: it lives only in the Hub's `config.json` (owner-only,
like every device secret), is printed as `<hidden>`, is never in an error or a log line (a test
captures the whole log and looks for it, over plain HTTP and over HTTPS), and never reaches a
client (the API never shows driver config). What the person types in the panel is forgotten when
the search ends. For a device with `https` the proofs go over HTTPS to its key only, and a device
of the home whose key changed is never sent a proof by the panel's search either.

## HTTPS (factory firmware 2.0.0 and later)

Shelly's documentation ("Sys" → "Enhanced Security", and "Setting up HTTPS on your Shelly
device"):

- "Devices shipped from factory with firmware 2.0.0+ come with HTTPS already enabled using
  certificates issued by Shelly's internal PKI", with `enhanced_security` on, and it cannot be
  turned off on them.
- "The plain HTTP listener on port 80 continues to operate but will redirect all requests to
  HTTPS when enhanced_security is enabled"; HTTPS is "available on port 443".
- "Devices that were updated to firmware 2.0.0+ (but not originally shipped with it) do not have
  factory-provisioned certificates and serve only plain HTTP by default."

So a device bought new now may answer `POST /rpc` and the WebSocket on port 80 only with a
redirect. Before this, the driver followed no redirect and spoke no HTTPS: such a device could not
be found from the panel nor controlled.

### What the driver does

- **Plain HTTP stays as it was.** A device that answers plain HTTP is spoken to exactly as before.
- **A redirect is never followed.** A `3xx` answer to plain HTTP means "this device asks for
  HTTPS". Only the port of an `https://` `Location` is taken (443 when it names none, or when there
  is no `Location`); the request never goes to a host a redirect names. A redirect to anything but
  HTTPS is an error.
- **Its key is pinned when it is added.** The panel's search meets such a device over HTTPS: a
  first handshake notes the SHA-256 of the public key in its certificate (its
  SubjectPublicKeyInfo, as RFC 7469's `pin-sha256`), and everything after that (who it is, what it
  has, the password if it has one) goes to that key only. Its entry keeps the key and the port
  (`https`).
- **From then on, HTTPS to that key and nothing else.** Requests go to
  `https://<host>[:port]/rpc`, the push channel to `wss://<host>[:port]/rpc`. The driver never
  speaks plain HTTP to a device with `https` again, not even to ask who it is, and the panel's
  search asks it over HTTPS to its key at the address the home has for it. (At an address where
  the home has no pinned device, the search's first "who are you?" is plain HTTP: it cannot know
  who is there.)
- **A changed key is a refusal, never a new pin.** A device that shows another key (it was reset,
  given a new certificate, or something else answers in its place) is treated as not responding,
  is sent nothing, not even a password proof, and the log says what to do: "the device's secure
  connection shows another key than the one noted when it was added, so it is not used: if it was
  reset or given a new certificate on purpose, remove it from the home and add it again from the
  panel". Adding it again is the only way to a new key. A certificate that cannot even be read
  counts as another key. The panel's search, asking it over HTTPS to its key, gets nothing and
  does not list it; the panel shows it only as not responding until the screens carry the
  sentence below (a status of its own in the search's list would need a change to the panel's
  types, left for the interface's redesign).
- **A device that asks for HTTPS while its entry has no key** (an entry written by hand, or a
  device that started redirecting after it was added) is refused the same way: the driver does
  not trust the first key it meets at some later moment. The log says: "the device asks for a
  secure connection and the home has no key noted for it: remove it from the home and add it
  again from the panel". A refused device is not looked for at other addresses: it did answer
  at its own, and something elsewhere claiming its id is not it.
- **A device that redirects only some requests** still works. One that redirects `POST /rpc` is
  met over HTTPS when it is added, and then uses HTTPS and its secure WebSocket. One that redirects
  only the WebSocket's upgrade is added as a plain device and read every few seconds, without its
  push channel.

For later screens (none is built yet; the panel only shows the device as not responding), the
sentences, in the glossary's words (`{{name}}` is what the household calls it):

| When | English | Spanish |
|---|---|---|
| Its key changed | "{{name}} has changed, so VESTA no longer recognises it. If you reset it, remove it and add it again." | "{{name}} ha cambiado y VESTA ya no lo reconoce. Si lo has restablecido, quítalo y vuelve a añadirlo." |
| It asks for HTTPS and its entry has no key | "{{name}} now asks for a safer connection. Remove it and add it again so VESTA can recognise it." | "{{name}} ahora pide una conexión más segura. Quítalo y vuelve a añadirlo para que VESTA lo reconozca." |

### How the home knows it is its device

The TLS library is the workspace's own: **rustls** with the **ring** provider (`reqwest`'s
`rustls-no-provider` backend for requests, `tokio-rustls` for the push channel). No cryptography
is written here and there is no `unsafe`. `src/tls.rs` replaces one check and only that one:

- **Checked, on every connection, by rustls:** the handshake's signature against the public key of
  the certificate the device sent (`rustls::crypto::verify_tls12_signature`,
  `verify_tls13_signature`), so the device proves it holds the private key; TLS 1.3 and 1.2 alike
  (a test shows a server that shows the right certificate but signs with another key is refused,
  over both).
- **Replaced by the pin:** the chain to a trusted authority and the name check. Shelly's internal
  authority is not published, and a device on the home network has no name a public authority
  could vouch for. Instead the certificate's public key must be the pinned one.
- **Not checked:** the certificate's dates (a pinned key does not expire with them, and a device
  may not know the time), issuer and names.

**Where the pin lives:** in the device's entry in the Hub's `config.json` (`https`), written by
the panel's search when the device is added, next to the address. It is not a secret (it opens
nothing, it only recognises the device), but like all driver config it never leaves the Hub: the
API shows nothing of it. The driver never writes it.

### The first contact: trust on first use

The key a device shows the first time is believed: that is **trust on first use**, and it happens
in one place only, when the device is added from the panel.

- **Against today's plain HTTP, it protects:** everything after the device was added. Someone on
  the home network can no longer read what the home and the device say (the password's proofs, the
  states, the commands), nor answer in the device's place (a different key is refused), nor make
  the home follow a device that claims its id at another address.
- **It does not protect:** the moment the device is added. Someone already on the home's Wi-Fi at
  that moment, able to answer in the device's place (by taking its address, or sitting between the
  Hub and it), could show their own key; the home would then pin their key and keep talking to
  them. Nothing on the wire can tell, since Shelly's authority is not published. Plain HTTP had
  that weakness at every moment; with the pin it is one moment, chosen by the person adding the
  device.
- **Two answering as one.** Something that announces itself at another address with the same id
  (on plain HTTP it would always answer before a device that asks for HTTPS) is not a way in:
  when two things answer the search as one device, neither is offered, and the log says so.
- **Nor what was done to the device before:** a certificate planted on a device during its open
  set-up window is the key it shows (`docs/architecture/new-devices.md`, "As it left the factory").

### What firmware 2.0.0 and later changed besides

From the documentation's changelog and its "Authentication" page, read on 2026-12-01:

| Change | What the driver does |
|---|---|
| HTTPS by default and the redirect (2.0.0, factory devices only) | The above. |
| "RFC 7616-compliant nonce management" (2.0.0): a nonce valid for an hour or 30 000 requests, the count strictly increasing, `stale=true` with a new nonce | Already so: the last nonce is reused with a count that goes up, one request at a time; a refusal (stale or not) brings one retry with the new challenge, never more. |
| Brute-force protection (2.0.0): after 10 failures in 10 minutes, `429` and delays of 10 s up to 5 minutes | A `429` is "slowing down attempts"; the driver never retries a refused proof more than once, and keeps to its reading interval. |
| A device id renamed on the 1PM Mini Gen3/Gen4 in 2.2.0, put back in 2.2.1 | An answer with another id is "a different device"; a device on 2.2.0 shows as not responding until 2.2.1. Nothing to change. |
| "Reject cross-origin (CSRF) requests on the /rpc endpoint" (2.2.2, not released yet) | VESTA's requests carry no `Origin`; unaffected, to confirm once it ships. |
| Secure provisioning (1.7.5), pairing for RPC over Bluetooth (2.0.0) | Set-up only, not this driver's (`docs/architecture/new-devices.md`). |

## Something new: a device out of its box (steps 4a and 4b, not offered yet)

`src/new_device/` sets up a Shelly that has never been on a network, through the Bluetooth a
phone lends the home (`docs/architecture/new-devices.md`). It is built from Shelly's pages and
proven against pretend devices only.

**No household is offered it yet.** Today's panel lists every provider as an app to connect, and
only a phone can start this one. The phone's radio (step 5) and the redesigned screens come first.

- **Step 4a** goes as far as the device joining the Wi-Fi and being found on the home network.
- **Step 4b** saves it and protects it, in `protect`:
  1. **Saved first.** The entry is saved with a password the home makes (32 random bytes; nobody
     sees it), marked `protection_pending`. The device asks for no password yet, so the driver
     talks to it as to any other.
  2. **A device the home already has** (its Shelly id is in an entry) is "already set up", before
     anything is sent to it. Letting a reset device take its old entry's place needs two things:
     positive evidence that it was reset, and the household saying on a screen that it is that one.
     That is designed with the screens: an old device that is merely off must never lose its
     entry to a pretend one.
  3. **Protected**, on the home network, in the work after saving (whatever happens to the
     screen):
     - immediately before, still no password on it (someone else's: its entry goes);
     - its entry still there as saved (taken out meanwhile: nothing is sent);
     - `Shelly.SetAuth` with `ha1` only, then proven: refused without it, answered with it. The
       password itself is never sent, but `ha1` is as good as it for the device. To a device
       without HTTPS it crosses the home network in the clear: anyone listening there at that
       minute could learn what opens it (`new-devices.md`, threat model);
     - its access point and its RPC over Bluetooth off, and read back;
     - checked again as it left the factory, its cloud still off (a change: its entry goes);
     - the mark cleared.

     Not reached: nothing undone. The device works, with its mark and no password yet. A later run
     finds the home's password already on it and goes on from there.
- **Not built yet:**
  - taking a reset device's old entry's place;
  - "Protect it" for an entry whose protection did not finish (`POST /api/v1/devices/{id}/protect`);
  - `mock_shelly --new`;
  - the whole flow through a real Hub.

  These come with the phone's radio and the screens.

The pieces:

- **`air`**: what a device says before anyone connects. These are the blocks of its
  manufacturer data under Allterco's id `0x0BA9`:
  - flags: discoverable, RPC on, locked;
  - its address;
  - its model.
- **`gatt`**: RPC over Bluetooth, framed as Shelly's knowledge base describes.
  - The request's length (4 bytes, big endian) goes to TX control, then the request goes to the
    data characteristic in chunks.
  - The answer's length is read from RX control (0 while there is none), and the answer from data,
    in chunks, up to 64 KiB.
  - Each request has 20 s in all.
  - The frames are made in room set aside first and wiped when dropped. Nothing is logged.
  - Only the set-up list's requests can be sent: `BleRpc::call` takes a `Setup`.
- **`setup`**: the set-up requests, a closed list of their own (the everyday one never writes
  settings). It allows reads, then writes only at these steps:
  - `Cloud.SetConfig` (off, before joining);
  - `WiFi.SetConfig` (the home's network, at most three times);
  - then, in 4b, `Shelly.SetAuth`, the access point off, and Bluetooth RPC off.

  A test pins the list. Never: a reset, an update, a reboot, an input mode, a script, a backup.
- **`near` and `flow`**: steps 1 to 9.
  1. Look near the person.
  2. Choose. Closest first. Two advertisements that claim one address are both refused.
  3. Check it, without writing anything:
     - Who it is. Its id must end with its address, the address it reports must be the one its
       advertisement gave, and no other advertisement may claim that address.
     - That it is still waiting: `provision: pending`, and no password on it.
     - That it is not in the home already (step 4b will replace it instead).
     - What it is.
     - That it is as it left the factory.
  4. Is this the one? The check is chosen by the device's model, never by what the device reports
     having:
     - a switch input for most models;
     - a plug's button;
     - for meters, the last four characters of the code on the label.

     For a switch or a button:
     - The flow picks 2 to 5 flips and a "Now" at a random moment, 3 to 11 s on.
     - The first flip must come within 2 s of "Now", with none before it.
     - The device is read at the same pace until a fixed end, and the try is decided only then. So
       nothing on the radio tells a device when "Now" was or whether its count was right.
     - Three tries.

     The label is not a secret, since the device advertises its address. It means something only
     because no other advertisement may claim that address.
  5. Choose the Wi-Fi.
  6. Turn its cloud off, and read it back.
  7. Check again, by a fresh scan just before the password, that nothing else nearby claims its
     address.
  8. Join.
  9. Find it on the home network: at the address it reports if that is a private or link-local one,
     else among at most 16 devices announced at such addresses. It must answer with the id and
     address seen over Bluetooth, with no password and `provision: confirmed` (a set-up just done).
     An existing device is never taken for it.

  **What a guessing impostor still has, with the switch or button check.** It does not know the
  count or "Now". Each try passes for it at most 1 time in 16: a quarter for the count, and a quarter
  at most for a first flip inside the 2 s after a "Now" it cannot see. Over three tries, that is
  about 18 %. Before that, it must also:
  - be the one chosen;
  - hang together with its own advertisement;
  - be the only one claiming its address, and its address's last two bytes, both when chosen and
    just before the password.

  **The label check** (meters) holds only while the real device advertises its address nearby. An
  impostor then cannot claim the same last two bytes without both being refused. A device that
  advertises no address gets no label check.

  A prepared relay of the real device passes all of this, as `new-devices.md` says. A stronger check
  (a "Now" for each flip) is a decision for the owner.
- **`pretend`** (feature `mock`): a pretend radio over `MockShelly` devices out of their box
  (`MockDevice::fresh_1pm`). Their set-up window runs on the clock, they answer the set-up list,
  they join only with the right password, and they are on the network only once joined.

### The probe: what to run the day the devices arrive

`examples/shelly_probe.rs` asks a real device what only a real device can tell (the list below,
items 31 to 36, and `new-devices.md`'s "Unverified"). Its Bluetooth half runs on a Mac.

- Its questions go to the terminal, and its answers go to stdout. Each command below sends stdout to
  a file and still shows every question.
- The Wi-Fi password is read from the terminal with echo off, a byte at a time, into room that is
  wiped. It is never printed. If the probe cannot turn echo off, it does not ask.
- If you stop the probe with Ctrl-C while it asks, type `stty echo` to see your typing again.

1. Switch the new device's power on (it waits about 15 minutes). Stand next to it with the Mac.
2. Run `cargo run -p vesta-driver-shelly --example shelly_probe -- scan > scan.txt`.
   - The first time, macOS asks whether Terminal may use Bluetooth: allow it.
   - The output lists every advertisement under Allterco's id and the last four characters of
     each device's address.
3. Run `cargo run -p vesta-driver-shelly --example shelly_probe -- read <last 4> > read.txt`.
   - This connects, lists every service and characteristic with what each allows, and asks only
     read-only questions: its whole configuration, scripts, hooks, schedules, keys, its status,
     and the networks it hears.
   - It changes nothing.
4. Run `cargo run -p vesta-driver-shelly --example shelly_probe -- watch <last 4> > watch.txt`.
   Then flip the wall switch slowly, three times, and three times quickly, within 30 s.
5. Optionally, with Bluetooth recording on another machine (the sniffer of
   `new-devices.md`, "What to buy"), run
   `cargo run -p vesta-driver-shelly --example shelly_probe -- join <last 4> "<your Wi-Fi>" > join.txt`.
   - It asks for the password in the terminal and never prints it, waits for a typed `yes`,
     sends one `WiFi.SetConfig`, and prints how joining goes.
   - This is the only command that changes the device.
6. Once it is on your Wi-Fi, run
   `cargo run -p vesta-driver-shelly --example shelly_probe -- http <its address> > http.txt`.
   - This works on any computer.
   - It checks how the device answers plain HTTP and its WebSocket, and reads its HTTPS
     certificate.
   - The certificate is saved as `shelly-probe-cert.pem` in the system's temporary folder (the
     output says where). Also save the output of `openssl x509 -in <that file> -noout -text >
     cert.txt`.
7. Do the same with a device updated to 2.0.0 or later and one that came with it, if you have
   both.

**What to send back:** the `.txt` files and the model of each device. They hold:
- your devices' ids and addresses;
- the names of the networks your devices hear, your neighbours' included.

Keep them out of the repository and send them privately. The Wi-Fi password is in none of them.

Only the facts go into this README, with ids, addresses and network names left out: a UUID's
role, a byte order, a state's name, a timing, a model's settings.

## Units and signs

The documentation's units are VESTA's: W, V, A, Wh, brightness and cover position in percent with
`100` fully open. Nothing is converted.

- **Power** is passed on as the device reports it. On a `grid` meter, negative is exporting
  (`capabilities.md`). The documentation does not state the sign; its own `EM.GetStatus` example
  shows a negative phase (`b_act_power: -951.1`).
- **Energy** is reported only from the meters' counters that the documentation calls "perpetual"
  (`emdata`: `total_act`, `total_act_ret`; `em1data`: `total_act_energy`,
  `total_act_ret_energy`), as `energy_wh` and `energy_exported_wh`. The `aenergy` counters of
  switches, lights, covers and `pm1` are left out: the Shelly app can reset them, and the
  documentation does not say whether they survive a power cut; a counter that may reset is not a
  lifetime counter.
- **No reading** while a meter reports `power_meter_failure` or a value is `null`: the last one
  stays, nothing is made up.
- A cover that is `calibrating` has no known motion and publishes nothing until it is done.

## Battery sensors (Shelly BLU)

Shelly's BLU sensors run for a year or more on a coin cell and speak Bluetooth (the open
[BTHome](https://bthome.io/) format). A Shelly device of the current generations that is
already behind a switch in the home can listen for them and keep what they last said, readable
over the same local API this driver already uses. So a home with one such Shelly device has
door, window, movement and temperature sensors with nothing else to buy or plug in.

### Which Shelly devices hear them

"BTHome components" are "Available only for Gen 2 Pro\*, Gen 3, Gen 4" (the BTHome page; its
note continues "in Matter mode", read here as "also in Matter mode"), and each device's page in
the documentation lists them or not:

| Hears BLU sensors | Does not |
|---|---|
| **Pro** (Pro 1, Pro 1PM, Pro 2PM, Pro 4PM, Pro Dimmer, Pro 3EM, Pro EM, …) | **Plus** (Plus 1, Plus 1PM, Plus 2PM, Plus Plug S, Plus PM Mini, …): no "BTHome components" on their pages |
| **Gen3** (1 Gen3, 1PM Gen3, 2PM Gen3, 1 Mini Gen3, 1PM Mini Gen3, PM Mini Gen3, Plug S Gen3, Dimmer Gen3, …) | the Shelly BLU Gateway (Gen2) and the BLU Gateway Gen3: their pages list a `BluGw` (and `BluTrv`) component, not BTHome components |
| **Gen4** (1 Gen4, 1PM Gen4, 1PM Mini Gen4, 2PM Gen4, Dimmer Gen4, …) | battery-powered Shelly devices ("Observer is not applicable for battery-operated devices") |

Since firmware 1.5.0 listening is automatic (no "Bluetooth observer" to switch on); Bluetooth must
be on (`BTHome.GetStatus` reports `bluetooth_disabled` otherwise). Range is "30m in direct
visibility" (BLU documentation, "Welcome").

### What the household gets

Each sensor is **a thing of its own** in the home (its own name, room and "not responding"), not
a part of the Shelly device that hears it. Its one endpoint is `main`, type `sensor`:

| Sensor | Model (short name) | Shows | Not shown |
|---|---|---|---|
| Door/Window | SBDW-002C, SBDW-103C (ZB) | `contact` (open, closed), `battery` | tilt (`rotation`), light (`illuminance`, `light level`), its button |
| Motion | SBMO-003Z, SBMO-103Z (ZB) | `occupancy` (movement, none), `battery`; `occupancy.detected` when movement starts | light, its button |
| H&T | SBHT-003C, SBHT-203C (ZB) | `temperature`, `humidity`, `battery` | its button |
| Button | SBBT-002C | — listed as "not supported yet": only presses and a battery | presses ([no capability yet](../../../docs/architecture/capabilities.md#not-modelled-yet-button-presses-light-and-tilt)) |

The BTHome objects behind them (`src/blu/mod.rs`): window `0x2D`, door `0x1A`, opening `0x11` →
`contact` (`1`/`true` is open); motion `0x21`, occupancy `0x23` → `occupancy`; temperature `0x02`,
`0x45` → `temperature`; humidity `0x03`, `0x2E` → `humidity`; battery `0x01`, and the device's own
`battery` → `battery`, **low at 20 % or less** (as for robot vacuums, `capabilities.md`).

### Adding them from the panel

The same search as for Shelly devices: every device found that hears sensors (its status has
`bthomedevice` components) is asked which they are (`Shelly.GetComponents`), and each sensor is
listed next to the devices, **once**, even when two devices hear it. A device already in the home
is asked too (its status), so sensors bought later show up, but only at the address the home has
for it and only when it answers with its own id: its saved password is never used on something
that merely claims its id elsewhere on the network.

- Its name is the one given in the Shelly app, else its model's ("Shelly BLU DoorWindow"); the
  household can change it like any other.
- **ready**, **already here** (its address is in the home, shown with the home's name for it), or
  **not supported yet** (nothing but a battery to show, as a button).
- A sensor is heard through a Shelly device of the home. When the household chooses a sensor and
  no device that hears it is in the home yet, **the first device that hears it is added with it**
  (the result counts both). See [decision 2](#decisions-for-the-owner).

Its entry holds the sensor's address and what it reports, never a key:

```json
{
  "id": "front_door",
  "name": "Front door",
  "room": "hall",
  "driver": "shelly",
  "config": { "blu": { "addr": "00:00:5e:00:53:01", "model": 2, "parts": ["contact", "battery"] } }
}
```

| Key | Default | Meaning |
|---|---|---|
| `blu.addr` | (required) | Its Bluetooth address (lowercase). Every Shelly device of the home that hears it is listened to. |
| `blu.model` | — | Its Shelly BLU model id (`attrs.model_id`): how long it may stay silent depends on it. |
| `blu.parts` | (required) | What it reports: `contact`, `occupancy`, `temperature`, `humidity`, `battery` (at most 5). |
| `blu.max_silence_s` | from the model | Seconds without a word before it shows as not responding, 60–86400. |

Anything else (a `key`, a `host`) is refused.

### How it reads them

- **Through the device's own driver, on its channel.** The `bthomedevice:<id>` (one per sensor:
  `battery`, `last_updated_ts`, `errors`) and `bthomesensor:<id>` (one per value: `value`,
  `last_updated_ts`) components come with the device's status (`Shelly.GetStatus`, "the status of
  all the components") and its `NotifyStatus`, so a door opening shows at once. Which sensor and
  which value each one is (`addr`, `obj_id`, `idx`) is read with `Shelly.GetComponents`, once,
  and again only when the device's settings change (within twice the request timeout in all, and
  only from the device with its own id). Until it is read again after a change, the device tells
  nothing about its sensors: a sensor swapped for another in the Shelly app never gets the other
  one's values. No connection of its own: one channel per Shelly device, whatever the number of
  sensors (a device allows six).
- **Shared by the home.** Every Shelly entry of the home is built by one factory
  (`vesta_driver_shelly::factory`) that holds a `blu::Hearing`: devices tell it what they hear,
  each sensor's driver (`blu::BluDriver`) asks it for its own address.
- **Time.** A device stamps each packet with its own clock. The difference between its clock and
  the hub's comes with every full status (`sys.unixtime`), so "when was it heard" is right even
  when the two disagree. A device that does not know the time (`sys.unixtime: null`, as without
  internet), or a stamp more than two minutes ahead of the hub's clock, cannot be dated: a reading
  then counts only from the moment VESTA sees its stamp change, never from before (a door is not
  shown at all until it is next heard).

### Responding, and not

A sensor that only speaks when something happens cannot be asked how it is. VESTA's answer:

- **Responding** while at least one Shelly device that answers knows the sensor, can read it,
  and heard it within its longest documented silence, **twice over plus ten minutes** (only
  such devices count, so one that stopped hearing it cannot vouch for an old value while another
  hears it):

  | Model | Documented to speak at least | Not responding after |
  |---|---|---|
  | H&T (SBHT-003C), H&T ZB | "every 1 minute" | 12 min |
  | Door/Window ZB (SBDW-103C) | its "Device-Id packet", every 60 minutes | 2 h 10 min |
  | Motion ZB (SBMO-103Z) | its "Device-Id packet", every 120 minutes | 4 h 10 min |
  | Door/Window, Motion, Button, unknown | its identification packet "at device power on / restart and every 6 hours" | 12 h 10 min |

- **Not responding** otherwise: the Hub shows its last state as unavailable, never as current.
  **A door nobody has heard from for too long is not shown as closed**, and one never heard (or
  only heard by a device without a clock) is not shown at all. Between events a door/window
  sensor *is* responding: it reports every change at once and is documented to speak at least
  every 6 hours, so "closed, last heard 3 h ago" is what is known. How long is too long is
  [decision 1](#decisions-for-the-owner); the installer can set it per sensor (`max_silence_s`).
- **A device that cannot read it** (an encrypted sensor whose key is missing or wrong on the
  device: `errors` holds `key_missing_or_bad`, `decrypt_failed`, `parse_failed` or
  `unencrypted_data`) does not count; with no other device hearing it, the sensor is not
  responding and the Hub's log says why, in plain words.
- **Battery**: the device's `battery` for the sensor (percent), low at 20 % or less.
- **Last heard**: each time a sensor is heard anew, and when it stops responding, its driver
  tells the Hub when it was last heard (`EventSink::availability_heard`): the time a device heard
  it, on that device's clock corrected to the hub's, not the time the Hub read the device. So
  "Last heard 3 h ago" is right even just after the Hub starts, and stays on "Not responding".

### Two devices, one sensor

One sensor, one thing: each device's readings go into the shared `Hearing` under the sensor's
address, and each part shows **the newest reading** from any device that answers (by the hub's
clock, after each device's clock is corrected). While one device still hears it, it stays
responding. The documentation says nothing about two devices hearing the same sensor; each keeps
its own components, and BTHome's packet id lets each one drop repeats.

### A device that goes away

What a device heard stops counting the moment it stops answering (three failed readings, as for
its own parts) or is removed from the home: its sensors stay responding only through another
device that hears them, otherwise they are not responding at once. It counts again when it
answers.

### Encrypted sensors

A BLU sensor's data can be encrypted (AES-CCM, as BTHome specifies). The key is generated in the
sensor when a 6-digit passkey is written to it, and is read **from the sensor, over Bluetooth, by
Shelly's own app** ("The encryption key can be obtained by reading it from the device (pairing is
required)"; "Ecryption can be easily done using the Shelly mobile applications"). The device that
hears the sensor holds it in the sensor's settings (`BTHomeDevice` config `key`): "Can only be
set, not displayed in `GetConfig` response". So:

- **VESTA never needs the key to read a sensor**: the device decrypts. VESTA never asks for it,
  never stores it, never logs it; a sensor's entry cannot hold one (it is refused), and the
  settings read from the device keep only the address, object, index, name and model, so even a
  device that showed a key would not have it copied (a test proves it with a pretend device that
  does: `tests/password_never_logged.rs`).
- A sensor that must be encrypted is encrypted in Shelly's app, and its key given to the device
  there.

### Pairing a new sensor from the panel

**Decided by the owner on 2026-12-01 (decision 3): yes, for unencrypted sensors.** "Connect an
app" → **"Shelly BLU"** (`blu::BluPairing`, `src/blu/pairing.rs`) pairs a new sensor with a Shelly
device of the home, over the device's local API: no Shelly app, no account.

1. **Looking.** Every Shelly device of the home that can listen (Pro, Gen3, Gen4; a Plus is never
   asked) is asked who it is (without its password: a device answers that without one), which
   sensors it already has (`Shelly.GetComponents`), and then to look for sensors nearby for 30 s:
   `BTHome.StartDeviceDiscovery`, sent on a push channel of its own, because the
   `device_discovered` events come only that way ("notifications cannot be received over HTTP").
   That is one more of the device's six channels, for about 35 s. A device that asked for HTTPS
   when it was added is looked and paired through over HTTPS and `wss://`, to its pinned key
   only, like everything else VESTA sends it. The person presses the sensor's
   button meanwhile (a door sensor: opens and closes the door). **Never asked**: a device set up
   to be watched only (`read_only`) or read now and then (`"push": false`), one saved without its
   own id, and one that answers with another id.
2. **The list.** Each sensor heard, once, through the device that hears it best (`rssi`), the
   strongest first (the one being pressed is usually nearest, a neighbour's last):
   - **ready**: a known model (door/window, motion, H&T), unencrypted; or one already paired with
     any device of the home that looked, but not in the home yet (it is then carried on with that
     device, never paired with a second one);
   - **already here**: its address is in the home (shown with the home's name for it);
   - **not supported yet**, each with a sentence (`FoundThing.note`, English and Spanish) saying
     why and what to do: **locked with a code** ("It is locked with a code. Pair it once with the
     Shelly app, then find it here with “Shelly”."); a **button** ("VESTA cannot show its presses
     yet"); a kind VESTA does not know.
3. **Pairing what was chosen.** First, who answers at the device's address, again: minutes may
   have passed, and nothing is written unless it is still the device chosen; every answer while
   pairing must carry that device's id. Then `BTHome.AddDevice` on that device (the id it reports
   for the new sensor must be a new one, 200–299); then which values the sensor
   has sent (`BTHomeDevice.GetKnownObjects`, asked again for up to 10 s while it has said nothing,
   else the values its model is documented to send); then `BTHome.AddSensor` for each value VESTA
   shows. Its entry is the same as when it is found with "Shelly" (`{ "blu": … }`), and the
   device's own driver hears it from then on (its settings changed: it reads which sensor is
   which again within 2 s, and at once the first time).

**Never a sensor nobody can see.** A pairing that stops halfway is undone when nothing of it
reports yet: `BTHome.DeleteDevice`, only for a sensor this pairing added, and only after the
device confirms that component is the chosen sensor's (it reads which sensor is which first). If
that fails too (the device stopped answering), the sensor stays paired and **pairing it again
carries it on**: it is listed as ready, nothing is added twice, only its missing values are. A
sensor already paired with a device (in the Shelly app, or by a pairing that stopped) is never
removed. Each pairing runs as a task of its own, so one that has started always ends, undo
included, even if the Hub stops waiting (it waits 90 s); the add starts no new pairing after 60 s,
and the ones left are added by doing it again.

**Only the pairing can send these.** The four requests carry a token (`blu::pairing::Pairs`) only
that module can make, so the compiler keeps the rest of the crate (the device's own driver, the
search) from ever sending them; a test also reads every other source file to catch one named by
mistake.

**Encrypted sensors are never paired here.** The device needs the sensor's key, which only
Shelly's app can read from the sensor; VESTA never asks for it, keeps it or logs it. Such a
sensor is paired once with the Shelly app, then found with "Shelly" like any other.

What the panel's flow will need on the new design (each state, its sentences in English and
Spanish): [`capabilities.md`](../../../docs/architecture/capabilities.md#pairing-a-new-sensor-on-screen-to-build).

### Decisions for the owner

**Decided by the owner on 2026-12-01, as recommended** (all six).

1. **How long a sensor may stay silent** before it shows as not responding (table above):
   twice its documented longest silence plus ten minutes, so 12 h 10 min for a door/window sensor
   without beacon mode. Shorter catches a dead sensor sooner but makes healthy ones flicker; a
   household that cares about a door can turn on the sensor's "beacon mode" in Shelly's app and
   the installer can then set `max_silence_s` to minutes. *Recommended: as built.*
2. **Adding a sensor brings the device that hears it** when none is in the home: the list shows
   them side by side, and choosing only the door adds the door and the device (the count says 2).
   The other way would be to offer the sensor only once its device is chosen or in the home.
   The cost: something on the home network that pretends to be a Shelly device hearing a real
   sensor would come along unticked (as it could be ticked by mistake today). *Recommended: as
   built (the persona does not know what a gateway is); the list of what was added could name the
   device that came along, when the screens are built.*
3. **Writing to a device to pair sensors from the panel** (above): four new requests in the
   closed list that change a device's settings. *Recommended: yes, for unencrypted sensors only,
   in its own pull request, with a reviewer.* Built: [pairing a new sensor from the
   panel](#pairing-a-new-sensor-from-the-panel).
4. **Low battery at 20 %**, the threshold already used for robot vacuums. Coin cells drop fast at
   the end; Shelly does not document a threshold. *Recommended: as built.*
5. **Button presses, light level and tilt**: not shown until `vesta-core` has a capability for
   them ([`capabilities.md`](../../../docs/architecture/capabilities.md#not-modelled-yet-button-presses-light-and-tilt)).
6. **"Last heard" after a restart**: the Hub's `last_seen` is when the driver last published,
   which right after the Hub starts is the start time, not when the sensor last spoke.
   Responding and not responding are right regardless (the driver dates every reading); the
   words "Last heard 3 h ago" need a small `vesta-core` addition so a driver can say when its
   device was last heard ([`capabilities.md`](../../../docs/architecture/capabilities.md#sensors-on-screen-to-build)).
   *Recommended: add it with the sensor's tile.* Decided: yes; it is the next pull request.

## Sources

Shelly's Gen2+ API documentation, <https://shelly-api-docs.shelly.cloud/gen2/>, read in November
2026:

| Page | Used for |
|---|---|
| General → RPC Protocol | frames: request, response, notification |
| Knowledge base: "Communicating with Shelly Devices via Bluetooth Low Energy (BLE) Using RPC" (`kb.shelly.cloud`) | the RPC service and its data, TX control and RX control characteristics; the 4-byte big-endian length; the chunked reads |
| Bluetooth devices: Shelly BLU TRV (`docs-ble/Devices/BLU_ZB/trv`) | the same service's table, which names TX and RX control the other way round (item 31) |
| Bluetooth devices: "Common features" (`docs-ble/common`) | Allterco's id `0x0BA9`; the flags, address and model blocks "in scan response"; the flag bits (item 32) |
| Components → Sys | `provision` (`pending`, `confirmed`, `complete`, `locked`) and its windows; the `locked` flag (bit 5) |
| General → RPC Channels | `POST /rpc`, the WebSocket at `/rpc`, "limited to 6" channels, no keep-alive over HTTP |
| General → Notifications | `NotifyStatus` (lay over a known status, keys sent as `null` are gone), `NotifyFullStatus`, `NotifyEvent` |
| General → Authentication | digest with SHA-256, the HTTP and WebSocket challenges, `ha2` per transport, nonce reuse ("Nonce Handling (Firmware 2.0.0+)"), brute-force protection |
| ComponentsAndServices → Sys → Enhanced Security | HTTPS by default on devices from the factory with 2.0.0+, certificates from "Shelly's internal PKI", the redirect, `enhanced_security` permanent on them (read on 2026-12-01) |
| General → Setting up HTTPS on your Shelly device | port 443, "redirect all requests to HTTPS", devices updated to 2.0.0 serve plain HTTP, a mismatched certificate and key fall back to plain HTTP, removing a user's certificate restores the factory one (read on 2026-12-01) |
| Changelog | 2.0.0's "Security" list (nonces, brute force, the redirect), 2.2.0/2.2.1 (the renamed ids), 2.2.2-beta (CSRF on `/rpc`) (read on 2026-12-01) |
| General → mDNS | `_shelly._tcp`, `gen=2`/`gen=3` in TXT |
| ComponentsAndServices → Shelly | `Shelly.GetDeviceInfo` (`id`, `gen`, `app`, `auth_en`), `Shelly.GetStatus`, `Shelly.GetConfig` |
| ComponentsAndServices → Switch, Light, Cover | the methods sent and the status fields read (`output`, `apower`, `voltage`, `current`, `brightness`, `state`, `current_pos`, `pos_control`); the note that `aenergy` includes returned energy |
| ComponentsAndServices → EM, EMData, EM1, EM1Data, PM1 | meter status fields and their units |
| Devices → Shelly Pro EM, Shelly Pro 3EM | which components those devices have (and the Pro 3EM's two profiles) |
| Dynamic Components; Dynamic Components → BTHome | ids 200–299, listing them with `Shelly.GetComponents`; "Available only for Gen 2 Pro\*, Gen 3, Gen 4"; listening automatic since 1.5.0; `BTHome.AddDevice`, `AddSensor`, `StartDeviceDiscovery` (`device_discovered`, `discovery_done`), `GetObjectInfos`, `GetStatus` errors (`bluetooth_disabled`, encryption counter); button sensors replaced by `BTHomeDevice` events since 1.6.0 |
| Dynamic Components → BTHome → BTHomeDevice | config (`addr`, `name`, `key` "can only be set, not displayed"), status (`battery`, `last_updated_ts`, `packet_id`, `paired`, `errors`), attributes (`model_id`, `model_idname`), `GetKnownObjects`, button and rotation events |
| Dynamic Components → BTHome → BTHomeSensor | config (`addr`, `obj_id`, `idx`), status (`value`, `last_updated_ts`), `value_change` / `state_change` |
| Dynamic Components → BTHome → BTHomeControl | BLU buttons mapped to a device's outputs on the device itself (not used; it keeps working without VESTA) |
| ComponentsAndServices → Shelly → `Shelly.GetComponents` | `offset`, `include`, `keys`, `dynamic_only`; `components`, `cfg_rev`, `offset`, `total`; its example |
| ComponentsAndServices → BLE | `BLE.StartPairing` is phones bonding with the device itself (not sensors); the observer obsolete since 1.5.0; scan manager; time beacons to BLU devices |
| Devices → Gen2, Gen3, Gen4 pages (e.g. Shelly 1 PM Mini Gen3, Shelly 1PM Gen4, Shelly Pro 1PM, Shelly Plus 1PM, Shelly BLU Gateway Gen3) | which devices list "BTHome components" |

Shelly's BLU documentation, <https://shelly-api-docs.shelly.cloud/docs-ble/>, read in December
2026:

| Page | Used for |
|---|---|
| Welcome | BTHome, "30m in direct visibility" |
| Common features | pairing with the sensor (hold the button 10 s; up to 4 peers), the identification packet "every 6 hours", the model ids table, beacon mode |
| Encryption | AES-CCM; the key generated in the sensor, read from it after pairing; passkey |
| Devices → BLU → Door Window, Motion, H&T, Button | each one's "BTHome sensor data objects", when it speaks |
| Devices → BLU ZB → Door/Window ZB, Motion ZB, H&T ZB | their Bluetooth device ids, beacon and "Device-Id packet" periods |

The BTHome format, <https://bthome.io/format/>: object ids, types and factors (window `0x2D`,
door `0x1A`, opening `0x11`, motion `0x21`, occupancy `0x23`, temperature `0x02`/`0x45`, humidity
`0x03`/`0x2E`, battery `0x01`, illuminance `0x05`, light level `0x64`, rotation `0x3F`, button
`0x3A`), and the packet id for repeats.

The fixtures in `fixtures/` are that documentation's examples with placeholder ids and addresses
(`fixtures/README.md` says which example each one is).

Where the documentation is inconsistent or silent, the choice is written down where it is made:
the per-method examples show answers under `params`, the protocol page under `result` (both are
read); the sign of power and whether `aenergy` survives a restart are not documented (see above);
the `BTHomeDevice` and `BTHomeSensor` status tables say `last_update_ts`, their examples
`last_updated_ts` (both are read).

## Unverified without real hardware

A first real device must confirm:

1. **The push channel over time**: that the device keeps the WebSocket open for hours, sends
   `NotifyStatus` for power changes (the Pro EM and Pro 3EM pages describe reporting thresholds),
   and accepts a full `Shelly.GetStatus` every 30 s on it; and that a device restart closes it so
   the driver reconnects (the mock closes it; a real device might leave it half-open until the
   30 s check).
2. **The sign of exported power** on `em` and `em1` (negative `act_power` when sending to the
   grid), and that `total_act` / `total_act_energy` count only energy taken (the Switch page says
   its `aenergy` includes returned energy; the meters' pages say nothing either way).
3. **Calibrated versus uncalibrated covers**: that `pos_control` and `current_pos` appear as
   documented, and how a cover reports itself while calibrating or after hitting an obstruction.
4. **Authentication on a protected device**: the `Authorization` header as built here, nonce reuse
   on firmware 2.0.0 and later, the stale-nonce path, the legacy numeric nonce on older firmware,
   and the WebSocket `auth` object (accepted on every request, not only the first).
5. **Discovery**: that Gen4 devices announce `_shelly._tcp` too (the page names `gen=2` and
   `gen=3`), that `Shelly.GetConfig` gives `sys.device.name` and each part's `name` as read here,
   and which `app` values plugs report (a relay is shown as a plug when `app` contains "Plug").
6. **Brightness 0 and transitions**: `Light.Set` with `brightness: 0`, and `transition_duration`
   in fractions of a second (the documentation says "number", in seconds).
7. **Android**: the wall tablet's app holds Wi-Fi's multicast lock for as long as the home runs
   (`docs/architecture/android-hub.md`), so a search should hear the devices; it has not been
   tried on a tablet.

BLU sensors (all of it is built from the documentation; nothing was tried on a real device):

8. **`Shelly.GetStatus` holds the `bthomedevice` and `bthomesensor` components**, and a
   `NotifyStatus` comes for each new packet. The Shelly page says GetStatus gives "the status of
   all the components"; the Dynamic Components page says a *list* of them needs
   `Shelly.GetComponents`; no example shows one in GetStatus. If a real device leaves them out,
   no sensor ever shows as responding (never a wrong state) and the fix is to read their status
   with `Shelly.GetComponents { include: ["status"] }` on the same schedule.
9. **Values come scaled** (temperature in °C as `21.5`, not `215`), binary values as `true` /
   `false` (the `BTHomeSensor.GetStatus` example) or `0` / `1`; `battery` in percent.
10. **Which values Shelly's app adds as `bthomesensor`** when it pairs a sensor (all it sends, or
    only some): a value without a component is not shown.
11. **`attrs.model_id`** carries the model ids of the BLU table (0x0002 for the Door/Window), and
    the ZB models' "Shelly Bluetooth Device Id" is the same number space.
12. **`sys.unixtime`** is `null` on a device that has no time, and `last_updated_ts` is on the
    same clock as `sys.unixtime`.
13. **`sys.cfg_rev`** goes up when a sensor is added or removed in the Shelly app (so VESTA
    reads which sensor is which again).
14. **The silences**: that a door/window sensor without beacon mode is heard at least every
    6 hours through a device (its identification packet), in a real home with walls.
15. **Two devices hearing one sensor**, each with its own components and stamps.
16. **Pairing without a Shelly account**: that Shelly's app pairs a sensor with a device over
    Bluetooth without signing in, and the device's web page can do it too.
17. **Encrypted sensors**: the `errors` a device reports with a missing or wrong key.

HTTPS (all of it is built from the documentation; nothing was tried on a device from the factory
with 2.0.0):

18. **What a device answers to plain HTTP**: the status of the redirect for `POST /rpc` and for
    the WebSocket's upgrade (`GET /rpc`), and its `Location` (`https://<ip>/rpc`? the root? a
    port?). The driver works with any `3xx` and either form, and the pretend device gives both
    (`301` to `/rpc`, `308` to `/`); a device that answered something else (a `400`, an HTML
    page) would not be recognised as asking for HTTPS.
19. **Whether it redirects every request**: the documentation says "all requests"; if the
    WebSocket is not redirected, push still works over plain HTTP for a device added plain.
20. **Which port `_shelly._tcp` announces** on such a device (80 is assumed; a device that
    announced 443 would not be met by the search).
21. **Its certificate**: that rustls can read it (it accepts version 3 certificates only and
    refuses unknown critical extensions; one it cannot read makes the device impossible to add,
    with a line in the log) and its key type: rustls with ring verifies ECDSA P-256 and P-384,
    Ed25519, and RSA of 2048 to 8192 bits, not P-521, which Shelly's HTTPS page lists among the
    curves a user's own certificate may use. Also the TLS versions it speaks (1.2 at least), and
    whether its key stays the same across a firmware update and after a factory reset (a key that
    changes with an update would make the device show as changed and need adding again).
22. **How long a handshake takes** on the device: every request is a new connection (the devices
    keep none alive), resumed when the device allows it; a command must still finish within the
    Hub's 5 s.
23. **`wss://` with digest**: that the WebSocket's `auth` object works the same over TLS.

Pairing from the panel (built from the documentation's BTHome pages and examples only):

24. **The discovery's events reach the channel that asked**: `BTHome.StartDeviceDiscovery` sent
    on a WebSocket, its `device_discovered` and `discovery_done` events as `NotifyEvent` frames on
    that WebSocket, and a protected device signing that channel in like any other.
25. **`encrypted` in `device_discovered`** tells a locked sensor apart (a sensor that does not
    say is treated as locked), and `shelly_mfdata.model_id` carries the BLU table's ids.
26. **`BTHomeDevice.GetKnownObjects` right after `BTHome.AddDevice`**: whether the values the
    sensor sent during the look are already known, or only after its next packet (VESTA asks again
    for 10 s, then adds the values its model is documented to send).
27. **`BTHome.AddSensor` for a value not known yet** is accepted, and the value appears when the
    sensor next sends it.
28. **`BTHome.DeleteDevice`** also removes the device's `bthomesensor` components, or leaves them
    (VESTA only deletes a device none of whose values it has added).
29. **A sensor heard by a device it is not paired with**: that `device_discovered` lists sensors
    already paired with another device of the home (VESTA then carries on with the one it is
    paired with).
30. **Looking does not disturb the device**: its own relay and the sensors it already hears keep
    working during the 30 s active scan.
31. **Which characteristic takes the request's length.** Shelly's pages disagree:
    - the knowledge base names `…5f74-785f63746c5f` (`_tx_ctl_` in ASCII) TX control;
    - the BLU TRV's API page gives TX control the UUID `…5f72-785f63746c5f`.

    The driver tries the knowledge base's first and the other once, and keeps the one that worked.
    The probe's `read` says which.
32. **The advertisement's byte order.** The "Common features" page does not state it for the flags,
    the address or the model. They are read least significant byte first, as Bluetooth does
    elsewhere.
33. **The blocks themselves**:
    - that a Gen2+ device waiting to be set up advertises them (the page documents Shelly's
      battery sensors);
    - whether they come in the advertisement or the scan response;
    - whether the address block is there;
    - the model ids of Gen2+ devices.
34. **Whether a pause is needed** between the length and the request: the knowledge base's example
    waits about a second; the driver does not.
35. **What a factory-fresh device holds**, model by model. The factory-state check refuses MQTT,
    an outbound WebSocket, UDP RPC, debug targets, a second Wi-Fi, an access point with a password
    or a range extender, scripts, webhooks, schedules, keys, a default configuration and a Matter
    network. If one ships with any of these, every new one of that model is refused until the list
    learns it.
36. **How joining shows**: the states of `WiFi.GetStatus` in order, how long `got ip` takes, how a
    wrong password shows (here: no `got ip` within 30 s), and how WPA3 networks are listed (`auth`).
37. **Which address the advertisement carries.**
    - The flow requires it to be the address the device reports.
    - If it is the Bluetooth address instead (on an ESP32 often the Wi-Fi address plus 2), or the
      same bytes in reverse, every real device stops with "VESTA can't use this one yet".
    - The probe's `read` prints both.
38. **How long one reading takes through a phone.** The first flip must come within 2 s of "Now".
    A flip is timed from when its reading was asked, but the phone's delay in showing "Now" and a
    person's reaction are not measured. The probe's `watch` shows how readings follow flips.
39. **Whether the label's last four characters are those of the address** the device reports
    (`new-devices.md`, item 12).
40. **`Shelly.SetAuth` right after joining**:
    - over plain HTTP or HTTPS;
    - whether `GetDeviceInfo` still answers without the password;
    - whether the password then also covers RPC over Bluetooth;
    - whether the access point and Bluetooth RPC stay off once switched off.

    (`new-devices.md`, items 9 and 10.)

## Tests

All against pretend devices on loopback (`src/mock.rs`): they answer `POST /rpc` and the WebSocket
like the documentation describes, check digest proofs for real (realm, a fresh nonce per
challenge, a count that goes up, the response), record every request, can stop answering and come
back, and change state by themselves.

- `src/config.rs`, `src/digest.rs`, `src/rpc.rs`, `src/model.rs`: parsing and validation, the RFC
  7616 vector and the documented challenges, the closed list and the documented frames, every
  component's mapping from the documentation's examples.
- `src/tls.rs`: the pin is the SHA-256 of the public key (the same for another certificate with
  the same key, another for another key), read back as written; a redirect gives only a port; a
  first contact notes the key and later only that key is taken (`KeyChanged` otherwise); a server
  that shows the pinned certificate but signs with another key is refused at first contact and
  later, over TLS 1.3 and over TLS 1.2 only.
- `src/tests.rs`, HTTPS, against a pretend device from the factory with 2.0.0 (its own key, the
  redirect): reached only over HTTPS and its secure WebSocket, also after a restart, never a plain
  request; a changed key refused and never pinned again (with and without push), nothing sent to
  it; a device that asks for HTTPS without a key in its entry refused, nothing sent over HTTPS;
  followed to a new address by its key, not to something claiming its id with another key or over
  plain HTTP; a password over HTTPS and its secure WebSocket; Bluetooth sensors heard through it;
  the panel's search finding a plain device and two that redirect (each kind of redirect) and
  pinning their keys; a protected one opened by its password; devices that redirect only `POST
  /rpc` or only the WebSocket; a device of the home asked by the search over HTTPS to its key, never
  plain, and, when its key changed, not asked anything nor listed; two things answering as one
  device, neither offered; an entry without a key not followed to something on plain HTTP that
  claims its id.
- `src/tests.rs`: a plug switched and its power shown; a button press pushed; the push channel
  dropping and coming back; polling without it; a device going away and coming back (with and
  without push); a protected device (with an expired nonce), a wrong and a missing password; every
  command's request; read-only; meters; another device at the address; following a device to a
  new address; the panel's search (statuses, entries, a password asked only when needed, nothing
  found).
- `src/blu/mod.rs`, `src/blu/hearing.rs`: BTHome objects to capabilities from the BLU pages'
  tables, readings, entries; which sensor each component is from the documentation's
  `Shelly.GetComponents`, `BTHomeDevice` and `BTHomeSensor` examples (`fixtures/`); the device's
  clock against the hub's, a device without a clock, a sensor it cannot read; two devices, the
  newest wins; reading the settings again only when needed.
- `src/tests.rs`, Bluetooth sensors: a door and a motion sensor heard through a pretend device
  (states pushed at once, `occupancy.detected`, a low battery, no commands, no channel of their
  own, the closed list); not responding while the device does not answer, and when it is removed;
  one sensor heard by two devices (one with its clock an hour ahead); a sensor silent for too
  long, never shown when too old; a device without a clock; a sensor its device cannot read; the
  panel's search (each sensor once, a button not offered, the device brought along, a sensor
  already here, a device already here).
- `tests/password_never_logged.rs` (feature `mock`): the whole log, captured, never holds the
  password (over plain HTTP and over HTTPS, found by the search and running), nor a sensor's
  encryption key, even from a device that shows it; the key never reaches the sensor's entry; a
  changed key and a device asking for HTTPS without a key are said in the log in the words above;
  and pairing a sensor through a protected device logs neither.
- `tests/mdns.rs`: real multicast DNS (on a port of its own) in one process with a long-lived
  daemon standing in for the home's own announcement: searches find the device (and leave out a
  Gen1 one), two at once each run their own daemon, and the home's announcement outlives them.
  Skipped where multicast is not available, unless `VESTA_REQUIRE_MULTICAST=1`.
- `crates/vesta-drivers/tests/shelly_hub.rs`: a real Hub, a pretend plug found, added through the
  session API, switched over the WebSocket, its power shown, its entry saved; then kept in a scene,
  renamed and moved to a room (still switched, settings kept), switched by the scene, and removed:
  its push connection closes and the device is asked nothing more.
- `crates/vesta-drivers/tests/shelly_https_hub.rs`: a real Hub, a pretend device from the factory
  with 2.0.0 found, added through the session API with its key and port saved in its entry,
  switched over the WebSocket over HTTPS only; nothing a client received holds its key, `https` or
  its config.
- `crates/vesta-drivers/tests/shelly_blu_hub.rs`: a real Hub, a pretend device that hears a door
  and a motion sensor found, the door added (its device comes along), heard closed, then seen
  opening over the WebSocket; its entry saved without a key; nothing a client received says how
  it is reached. And pairing through the Hub's session API: a device already in the home looks,
  the locked door is listed with its sentence, the new H&T is paired, added, and its temperature
  seen over the WebSocket.
- `src/blu/pairing.rs`, `src/rpc.rs`: the documentation's `device_discovered` and
  `discovery_done` examples, `added` and `GetKnownObjects` answers, which devices can listen, the
  four pairing requests' frames, and that no file but the pairing builds them.
- `src/tests.rs`, pairing: through a protected device (the H&T paired with its two values, the
  locked door never, only the closed list sent, then heard by the device's own driver); a pairing
  undone when its values cannot be added, left paired when it cannot even be undone, and carried
  on the next time without a second add; a sensor that has not spoken yet getting its documented
  values; nothing in the home that can listen (a Plus plug is never asked to look); a device
  watched only, read now and then, or saved without its id never asked; another device at the
  address never written to; a sensor carried on with the device it is paired with; pairing
  through a device that asked for HTTPS (nothing plain).

## Trying it without hardware

```sh
cargo run -p vesta-driver-shelly --features mock --example mock_shelly -- --kind plug --name "Desk lamp"
```

starts a pretend device on `127.0.0.1` and announces it on the **loopback interface only**, so a
hub on the same machine (`vesta-hubd --config …`) finds it from the panel and nothing else on the
home network hears of it. Kinds: `plug`, `pro4pm`, `dimmer`, `shutter`, `pro3em`, `proem`,
`pmmini`, `sensor`, `gateway`; `--password` protects it; `--https` makes it a device from the
factory with firmware 2.0.0 or later (HTTPS with a key of its own on a second port, plain HTTP
redirected there), which the panel's search pins.

**Sensors without buying anything**: `--kind gateway` is a 1PM Mini Gen3 that hears a door/window
sensor ("Front door") and a motion sensor ("Hallway motion"), and has two more nearby that are not
paired yet: an H&T, and a door sensor locked with a code.

1. With a hub running a home folder (`cargo run -p vesta-hubd -- --home <DIR> --ui web/dist`),
   Settings → "Connect an app" → **Shelly** lists the device and its two sensors; add them, then
   type in the example's terminal `door` (opens, then closes, the door), `motion` or `still`.
2. Then "Connect an app" → **Shelly BLU** looks for new sensors through that device: the H&T can
   be paired (type `ht` to make it speak once it is), the locked door says why it cannot. `quit`
   stops the example.
