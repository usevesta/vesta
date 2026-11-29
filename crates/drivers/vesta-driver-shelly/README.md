# vesta-driver-shelly

VESTA driver for **Shelly** devices of the current generations (**Gen2 and later**: Plus, Pro,
Gen3, Gen4), over their local RPC API. It is the only crate in VESTA that knows the brand: the Hub
and the wall panel see plain endpoints (`switch`, `light`, `window_covering`, `meter`) with
standard capabilities (see `docs/architecture/capabilities.md`).

Everything runs on the home network: no Shelly account, no cloud, no internet. The household adds
its devices from the wall panel (Settings → "Connect an app" → **Shelly**), which finds them on
the home network.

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

A device with one part has one endpoint, `main` (a plug, a dimmer); otherwise each part is
`<type>_<id>` (`switch_0` … `switch_3` on a Pro 4PM; `switch_0`, `em1_0`, `em1_1` on a Pro EM).

Meter roles are defaults: where a clamp sits is the installer's to say (`endpoints.<id>.role` in
`config.json`, `capabilities.md`). A three-phase meter is **one** endpoint, the total: VESTA's
model has no phases, and three `grid` meters would read as three connections to the grid.

Not shown yet (listed as "not supported yet" when found): colour and white-tone lights (`cct`,
`rgb`, `rgbw`), sensors (`temperature`, `humidity`, battery devices that sleep), inputs and
buttons, BLU gateways. Gen1 devices speak another API and are not looked for. Inputs, scripts,
schedules, webhooks and the device's own settings are out of scope.

## Adding devices from the panel

`ShellyDevices` (`src/account.rs`) is an `AccountProvider` with nothing to sign in to:

1. **"Looking for Shelly devices in your home…"** for about 5 s: it listens for devices announcing
   `_shelly._tcp` by multicast DNS, then asks each one who it is (`Shelly.GetDeviceInfo`, which
   answers without a password) and what it has (`Shelly.GetStatus`, `Shelly.GetConfig` for the
   names given in the Shelly app). At most 64 devices, 8 at a time, 3 s per request.
2. **A password, only if needed.** When a device that is not in the home yet has a password, the
   panel asks for it once ("Some of them have a password"). It is tried on every such device and
   accepted when it opens at least one; devices with another password are left out this time, and
   the help says to do it again for them.
3. **The list**: each device as **ready**, **already here** (its Shelly id is in the home; shown
   with the home's name for it) or **not supported yet** (none of its parts is one this driver
   shows). Sorted by name. Devices that announce themselves but do not answer are not listed.
4. The chosen ones become ordinary `config.json` entries: the parts the device reported, its id,
   its address, its password if it has one, the names of its parts (devices with several), and
   `outlet` as the type of a plug's relay. Ids come from the names (`desk_lamp`, `desk_lamp_2`, …).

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
| `components` | (required) | The parts shown, as the device reported them when it was added: `{ "type": "switch" \| "light", "id", "power"? }`, `{ "type": "cover", "id", "position"?, "power"? }`, `{ "type": "em" \| "em1" \| "pm1", "id" }`. `power`: it measures power; `position`: the cover is calibrated. At most 16. |
| `read_only` | `false` | Monitoring only: no switch, no brightness slider, no command is ever sent. Not allowed with a cover (its buttons cannot be hidden yet). |
| `push` | `true` | Listen to the device's push channel. `false`: read it every `poll_interval_ms`. |
| `poll_interval_ms` | 5000 | Between readings while the push channel is down, 1000–60000. |
| `request_timeout_ms` | 3000 | Per request, 200–4000 (below the Hub's 5 s command timeout). |
| `rediscover` | `true` | Follow the device to a new address (needs `device_id`). |

The hub learns what a device can do before the driver has talked to it, so `components` are
written down once, when the device is added (as a Tuya device's data points are). A device that
changes later (a cover calibrated after it was added, a relay switched to cover mode) is shown as
it was added; removing it from the home and finding it again picks up the change.

## How it reads the device

- **Push first.** The driver opens the device's WebSocket (`ws://<device>/rpc`), sends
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
  follows its own (same `device_id`).

One WebSocket per device, one HTTP request at a time per device. Shelly allows six simultaneous
non-persistent RPC channels; VESTA uses one, and the device's own app and web page keep working.

## What it sends: a closed list

`rpc::Request` is every request VESTA sends; a test asserts the list and that none of it writes
settings, reboots, updates, calibrates or resets counters.

| Request | When |
|---|---|
| `Shelly.GetDeviceInfo` | identify a device (finding it, following it to a new address) |
| `Shelly.GetStatus` | read it (push channel and polling) |
| `Shelly.GetConfig` | read the names of a device and its parts, once, when it is found |
| `Switch.Set { id, on }`, `Switch.Toggle { id }` | on, off, toggle |
| `Light.Set { id, on?, brightness?, transition_duration? }`, `Light.Toggle { id }` | on, off, toggle, brightness |
| `Cover.Open { id }`, `Cover.Close { id }`, `Cover.Stop { id }` | open, close, stop |
| `Cover.GoToPosition { id, pos }` | a position, only on a calibrated cover |

Never sent: `*.SetConfig` (so no power limits, no auto-off, no input modes), `Cover.Calibrate`,
`*.ResetCounters`, `Shelly.SetAuth`, `Shelly.Reboot`, `Shelly.Update`, `Shelly.FactoryReset`,
scripts, schedules, webhooks. The device's protections (overpower, overtemperature, the cover's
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
captures the whole log and looks for it), and never reaches a client (the API never shows driver
config). What the person types in the panel is forgotten when the search ends.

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

## Sources

Shelly's Gen2+ API documentation, <https://shelly-api-docs.shelly.cloud/gen2/>, read in November
2026:

| Page | Used for |
|---|---|
| General → RPC Protocol | frames: request, response, notification |
| General → RPC Channels | `POST /rpc`, the WebSocket at `/rpc`, "limited to 6" channels, no keep-alive over HTTP |
| General → Notifications | `NotifyStatus` (lay over a known status, keys sent as `null` are gone), `NotifyFullStatus`, `NotifyEvent` |
| General → Authentication | digest with SHA-256, the HTTP and WebSocket challenges, `ha2` per transport, nonce reuse, brute-force protection |
| General → mDNS | `_shelly._tcp`, `gen=2`/`gen=3` in TXT |
| ComponentsAndServices → Shelly | `Shelly.GetDeviceInfo` (`id`, `gen`, `app`, `auth_en`), `Shelly.GetStatus`, `Shelly.GetConfig` |
| ComponentsAndServices → Switch, Light, Cover | the methods sent and the status fields read (`output`, `apower`, `voltage`, `current`, `brightness`, `state`, `current_pos`, `pos_control`); the note that `aenergy` includes returned energy |
| ComponentsAndServices → EM, EMData, EM1, EM1Data, PM1 | meter status fields and their units |
| Devices → Shelly Pro EM, Shelly Pro 3EM | which components those devices have (and the Pro 3EM's two profiles) |

The fixtures in `fixtures/` are that documentation's examples with placeholder ids and addresses
(`fixtures/README.md` says which example each one is).

Where the documentation is inconsistent or silent, the choice is written down where it is made:
the per-method examples show answers under `params`, the protocol page under `result` (both are
read); the sign of power and whether `aenergy` survives a restart are not documented (see above).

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

## Tests

All against pretend devices on loopback (`src/mock.rs`): they answer `POST /rpc` and the WebSocket
like the documentation describes, check digest proofs for real (realm, a fresh nonce per
challenge, a count that goes up, the response), record every request, can stop answering and come
back, and change state by themselves.

- `src/config.rs`, `src/digest.rs`, `src/rpc.rs`, `src/model.rs`: parsing and validation, the RFC
  7616 vector and the documented challenges, the closed list and the documented frames, every
  component's mapping from the documentation's examples.
- `src/tests.rs`: a plug switched and its power shown; a button press pushed; the push channel
  dropping and coming back; polling without it; a device going away and coming back (with and
  without push); a protected device (with an expired nonce), a wrong and a missing password; every
  command's request; read-only; meters; another device at the address; following a device to a
  new address; the panel's search (statuses, entries, a password asked only when needed, nothing
  found).
- `tests/password_never_logged.rs` (feature `mock`): the whole log, captured, never holds the
  password.
- `tests/mdns.rs`: real multicast DNS (on a port of its own) in one process with a long-lived
  daemon standing in for the home's own announcement: searches find the device (and leave out a
  Gen1 one), two at once each run their own daemon, and the home's announcement outlives them.
  Skipped where multicast is not available, unless `VESTA_REQUIRE_MULTICAST=1`.
- `crates/vesta-drivers/tests/shelly_hub.rs`: a real Hub, a pretend plug found, added through the
  session API, switched over the WebSocket, its power shown, its entry saved; then kept in a scene,
  renamed and moved to a room (still switched, settings kept), switched by the scene, and removed:
  its push connection closes and the device is asked nothing more.

## Trying it without hardware

```sh
cargo run -p vesta-driver-shelly --features mock --example mock_shelly -- --kind plug --name "Desk lamp"
```

starts a pretend device on `127.0.0.1` and announces it on the **loopback interface only**, so a
hub on the same machine (`vesta-hubd --config …`) finds it from the panel and nothing else on the
home network hears of it. Kinds: `plug`, `pro4pm`, `dimmer`, `shutter`, `pro3em`, `proem`,
`pmmini`, `sensor`; `--password` protects it.
