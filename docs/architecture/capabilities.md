# Capability Model

Status: **accepted (v1 draft)**. This document defines how VESTA describes hardware to the Hub and the frontend without ever naming a brand.

## Principles
1. **Brand-free.** The frontend and `vesta-hub` only see endpoints and capabilities. Brands live exclusively inside `crates/drivers/*`.
2. **Matter-inspired.** The structure mirrors Matter's data model (node → endpoint → cluster) so a future Matter bridge is a translation table, not a rewrite.
3. **Reported by drivers.** A driver describes what the hardware can do. Users can change *presentation* (name, room, endpoint type, meter role), never capabilities.
4. **Data, not trait objects.** Capabilities, commands, state and events are plain serializable Rust types (`serde`), exported to TypeScript. One `DeviceDriver` trait executes typed commands.
5. **Honest features.** Each capability declares static `features` (what the hardware can do) separately from dynamic `state`. The UI renders controls from `features`; drivers never fake a feature.

## Structure

```
Device                      a physical unit known to one driver (e.g. a ceiling fan)
└── Endpoint                one controllable function of it (e.g. the fan, the light)
    ├── type                presentation: icon, default widget, sensitivity
    └── Capability          on_off, level, cover, …
        ├── features        static, reported by the driver
        └── state           dynamic, updated by the driver
```

Why endpoints: a ceiling fan with a light has **two** things that switch on and off. A flat device model makes "turn on" ambiguous. The same applies to multi-channel relays, power strips, or an EV charger that is also a household power meter.

### Addressing
- Device IDs and endpoint IDs are stable, lowercase `snake_case`.
- An endpoint is addressed as **`<device_id>/<endpoint_id>`** (a *target*), e.g. `living_room_fan/light`.
- Single-function devices expose one endpoint named `main`.

### Example (wire format)

```json
{
  "id": "living_room_fan",
  "name": "Living Room Fan",
  "room": "living_room",
  "online": true,
  "endpoints": [
    {
      "id": "fan",
      "name": "Fan",
      "type": "fan",
      "capabilities": {
        "on_off": { "state": { "on": true } },
        "fan": {
          "features": { "speed_steps": 6, "reversible": true },
          "state": { "speed": 3, "direction": "forward" }
        }
      }
    },
    {
      "id": "light",
      "name": "Light",
      "type": "light",
      "capabilities": {
        "on_off": { "state": { "on": false } },
        "level": { "state": { "level": 80 } },
        "color_temperature": {
          "features": { "min_kelvin": 2700, "max_kelvin": 6500 },
          "state": { "kelvin": 3000 }
        }
      }
    }
  ]
}
```

- `capabilities` is an object keyed by capability name. `features` is omitted for capabilities that have none; `state` is omitted while the driver does not know it yet (it never invents a value). A capability with neither (`trigger`, `doorbell`) is an empty object: `"trigger": {}`.
- Optional fields: device `last_seen` (RFC 3339) and endpoint `room`, which overrides the device's room.

### Example: a car charger and its meters

A charger that also reads the home's grid and consumption is one device with an endpoint per
function. The grid meter carries the contracted power as `limit_w`.

```json
{
  "id": "car_charger",
  "name": "Car Charger",
  "room": "garage",
  "online": true,
  "endpoints": [
    {
      "id": "charger",
      "name": "Car Charger",
      "type": "ev_charger",
      "capabilities": {
        "ev_charger": {
          "features": {
            "min_current_a": 6.0,
            "max_current_a": 32.0,
            "modes": [],
            "pause": true,
            "adjustable_current": true,
            "lock": true,
            "schedule": true,
            "charging_schedule": {
              "max_windows": 2,
              "weekdays": true,
              "overnight": true,
              "editable": true,
              "reports_windows": false,
              "saving_needs_internet": true,
              "refreshable": true
            }
          },
          "state": {
            "status": "charging",
            "power_w": 5092.0,
            "session_energy_wh": 4890.0,
            "session_duration_s": 3841,
            "current_a": 23.0,
            "auto_current": true,
            "phase_current_a": [22.94, 0.0, 0.0],
            "min_current_a": 6.0,
            "max_current_a": 30.0,
            "mode": "scheduled",
            "locked": false,
            "schedule_enabled": true,
            "charging_schedule": {
              "enabled": true,
              "windows": [
                { "start": "22:00", "end": "06:00", "days": ["monday", "tuesday", "wednesday", "thursday", "friday"] },
                { "start": "00:00", "end": "08:00", "days": ["saturday", "sunday"] }
              ],
              "origin": { "source": "charger", "at": "2026-11-28T09:30:00Z", "restored": false }
            }
          }
        }
      }
    },
    {
      "id": "grid",
      "name": "Grid",
      "type": "meter",
      "capabilities": {
        "power_meter": {
          "features": { "role": "grid", "bidirectional": true },
          "state": { "power_w": 5739.0, "limit_w": 5700.0 }
        }
      }
    },
    {
      "id": "house",
      "name": "House",
      "type": "meter",
      "capabilities": {
        "power_meter": {
          "features": { "role": "house", "bidirectional": false },
          "state": { "power_w": 5739.0 }
        }
      }
    }
  ]
}
```

### Example: a plug that is only watched, and a robot vacuum

A plug set up for monitoring only (`read_only` in its driver config) says so in its `on_off`
features: the UI shows whether it is on, without a switch. Its meter is a `load`. A robot vacuum
reports its charge as a `battery` capability on the same endpoint.

```json
{
  "id": "hall_plug",
  "name": "Hall lamp",
  "room": "hall",
  "online": true,
  "endpoints": [
    {
      "id": "main",
      "name": "Hall lamp",
      "type": "outlet",
      "capabilities": {
        "on_off": { "features": { "read_only": true }, "state": { "on": true } },
        "power_meter": {
          "features": { "role": "load", "bidirectional": false },
          "state": { "power_w": 12.5, "voltage_v": 227.2, "current_a": 0.112 }
        }
      }
    }
  ]
}
```

```json
{
  "id": "robot_vacuum",
  "name": "Robot vacuum",
  "online": true,
  "endpoints": [
    {
      "id": "main",
      "name": "Robot vacuum",
      "type": "robot_vacuum",
      "capabilities": {
        "battery": { "state": { "percent": 100, "low": false } },
        "robot_vacuum": {
          "features": { "start": true, "pause": true, "return_to_dock": true },
          "state": { "status": "docked", "cleaned_area_m2": 22.0, "cleaning_duration_s": 1800 }
        }
      }
    }
  ]
}
```

## Endpoint Types
The type decides the icon, the default widget and whether opening commands are sensitive. Capabilities decide the controls. Drivers report a default type; users may override it from the UI (e.g. "this relay is a light").

| Type | Typical capabilities | Sensitive opening/unlock |
|---|---|---|
| `light` | `on_off`, `level`, `color_temperature`, `color` | no |
| `outlet` | `on_off`, `power_meter` | no |
| `switch` | `on_off` | no |
| `fan` | `on_off`, `fan` | no |
| `window_covering` | `cover` (blinds, shutters, curtains, awnings) | no |
| `garage_door` | `cover` | **yes** |
| `gate` | `cover` or `trigger` | **yes** |
| `door` | `trigger` (electric strike, door opener) | **yes** |
| `lock` | `lock` | **yes** |
| `camera` | `camera`, `occupancy` | no |
| `doorbell` | `doorbell`, `camera`, `occupancy` | no |
| `sensor` | `occupancy`, `contact`, `temperature`, `humidity`, `battery` | no |
| `meter` | `power_meter` | no |
| `ev_charger` | `ev_charger` (its meters are sibling `meter` endpoints, see below) | no (but `ev_charger.unlock` is sensitive) |
| `robot_vacuum` | `robot_vacuum`, `battery` | no |

## Capability Catalog

| Capability | Features | State | Commands | Events | Phase |
|---|---|---|---|---|---|
| `on_off` | `read_only: bool` (optional; omitted = switchable) | `on: bool` | `on`, `off`, `toggle` | — | v1 |
| `level` | — | `level: 0–100` (%) | `set { level, transition_ms? }` | — | v1 |
| `color_temperature` | `min_kelvin`, `max_kelvin` | `kelvin` | `set { kelvin, transition_ms? }` | — | v1 |
| `color` | — | `hue: 0–360`, `saturation: 0–100` | `set { hue, saturation, transition_ms? }` | — | v1 |
| `cover` | `kind` (`blind`, `shutter`, `curtain`, `awning`, `garage`, `gate`), `position: bool`, `stop: bool` | `position: 0–100?`, `motion: opening \| closing \| stopped`, `open: bool?` | `open`, `close`, `stop`, `set_position { position }` | — | v1 |
| `fan` | `speed_steps: N`, `reversible: bool` | `speed: 1–N`, `direction: forward \| reverse` | `set_speed { speed }`, `set_direction { direction }` | — | v1 |
| `lock` | `unlatch: bool` | `lock_state: locked \| unlocked \| jammed \| unknown` | `lock`, `unlock`, `unlatch` | — | v2 |
| `trigger` | — | — | `fire` | — | v2 |
| `camera` | `two_way_audio: bool`, `snapshot: bool` | `stream_available: bool` | — (streams start through the signaling API) | — | v2 |
| `doorbell` | — | — | — | `doorbell.pressed` | v2 |
| `occupancy` | — | `occupied: bool` | — | `occupancy.detected` | v2 |
| `contact` | — | `open: bool` | — | — | v2 |
| `temperature` | — | `celsius` | — | — | v2 |
| `humidity` | — | `percent: 0–100` | — | — | v2 |
| `power_meter` | `role` (`grid`, `solar`, `load`, `ev`, `house`, `battery`), `bidirectional: bool` | `power_w`, `energy_wh?`, `energy_exported_wh?`, `limit_w?`, `voltage_v?`, `current_a?` | — | — | v2 |
| `ev_charger` | `min_current_a`, `max_current_a`, `modes` (`manual`, `solar`, `solar_grid`, `scheduled`), `pause`, `adjustable_current`, `lock`, `schedule` (bools), `charging_schedule?` (`max_windows`, `weekdays`, `overnight`, `editable`, `reports_windows`, `saving_needs_internet`, `refreshable`) | `status: disconnected \| connected \| charging \| paused \| waiting \| error`, `waiting_for?: schedule \| solar \| power`, `power_w`, `session_energy_wh`, `session_duration_s?`, `current_a`, `auto_current?`, `phase_current_a?: [A]`, `min_current_a?`, `max_current_a?`, `mode?`, `locked?`, `schedule_enabled?`, `charging_schedule?: { enabled, windows: [{ start, end, days }], set_elsewhere?: [{ start, end, days }], origin?: { source: charger \| saved \| sent, at, restored } }` | `pause`, `resume`, `set_current { amps }`, `set_mode { mode }`, `lock`, `unlock`, `set_schedule { enabled }`, `set_charging_schedule { enabled, windows }`, `refresh_charging_schedule` | — | v2 |
| `battery` | — | `percent: 0–100`, `low: bool` | — | — | v2 |
| `robot_vacuum` | `start`, `pause`, `return_to_dock` (bools) | `status: docked \| charging \| cleaning \| paused \| returning \| idle \| error`, `cleaned_area_m2?`, `cleaning_duration_s?` | `start`, `pause`, `return_to_dock` | — | v2 |

Notes:
- `on_off` + `level`: `level.set` on an endpoint that is off turns it on (like Matter's *MoveToLevelWithOnOff*). Dragging a slider must light the lamp.
- `cover` without `position` (e.g. many garage doors) only offers `open` / `close` (and `stop` if supported). `open` reports the end-stop state when a contact sensor exists.
- `power_meter.role` describes *where* the clamp sits, which only the installer knows. Drivers may default it; users set it during setup. It is the one feature users may override.
- `ev_charger.set_current` is always clamped to the range the charger accepts right now: `state.min_current_a..state.max_current_a` (the limits configured on the charger) within `features` (the hardware). The device's own limits (e.g. contracted-power control) always prevail — VESTA never replaces them (AGENTS.md rule 7).
- Every `ev_charger` command needs its feature (`pause` for `pause`/`resume`, `adjustable_current`, `lock` for `lock`/`unlock`, `schedule`, and the mode in `modes`); the Hub answers `unsupported` otherwise. A charger set up for monitoring only reports them all `false` and no modes, and the UI shows no controls.
- `ev_charger.auto_current: true` means the charger's own power control chooses the current by itself (e.g. to stay within the contracted power): `set_current` would have no effect, so drivers refuse it and the UI shows the current as set by the charger.
- `ev_charger.status: waiting` means a car is plugged in and the charger holds back by itself; `waiting_for` says why (`schedule`: outside the charger's hours, `solar`: not enough surplus sun, `power`: the home uses too much for even the minimum current), only when the charger makes it clear. `paused` is someone pausing it; `connected` is plugged in with no reason given (e.g. the car is full).
- `ev_charger.current_a` is the setpoint (what the charger offers the car); `phase_current_a` is what the car draws, per phase (L1 first).
- `ev_charger.mode`: `manual` charges at the set current (as fast as allowed), `solar` only with surplus sun, `solar_grid` with surplus sun topped up from the grid to the minimum current, `scheduled` as planned on the charger. Chargers whose schedule is a separate on/off (in any mode) report `features.schedule` and `state.schedule_enabled` instead.
- `ev_charger` charging hours (Matter: no EnergyEVSE equivalent; its `ChargingTargetSchedules` are "charged by" targets, not windows). The schedule **lives in the charger**, which follows it by itself, so it keeps working when VESTA, the panel or the internet are down (AGENTS.md rule 7). VESTA only stores hours in it and switches it on and off.
  - `features.charging_schedule` says what the charger holds and what VESTA can do: up to `max_windows` time windows; `weekdays`: each window can be limited to some days (otherwise every window is every day); `overnight`: a window may run past midnight (it ends before it starts); `editable`: `set_charging_schedule` works; `reports_windows`: the charger reports its hours by itself, so they are always current (when `false`, `state.charging_schedule` holds the last hours VESTA knows, read on request or saved from VESTA, which may have been changed elsewhere since, and is omitted until then); `saving_needs_internet`: storing the hours goes through the internet (switching the schedule on and off with `set_schedule`, and following it, do not); `refreshable`: `refresh_charging_schedule` works (only for chargers that do not report their hours; it may need the internet too). Omitted when the charger has no windows or they can only be seen and changed on the charger (or its own app); `set_schedule` still switches them on and off.
  - `state.charging_schedule`: `enabled` (same as `schedule_enabled`) and `windows`, each `{ start, end, days }`. A window that ends before it starts runs past midnight, and `days` are the days it starts on (Friday 22:00–06:00 ends on Saturday morning). Days are in week order. No windows: no hours are set on the charger. `set_elsewhere` (omitted when empty): hours the charger also follows that VESTA does not change, set outside VESTA in a place VESTA never writes (e.g. a V2C charger's second timer). The UI shows them under `windows`, never editable, with a line saying they were set outside this screen and can only be changed there.
  - `state.charging_schedule.origin` (only when `reports_windows` is `false`): where the windows come from, `source: charger` (read from it), `saved` (saved from VESTA and taken by the charger) or `sent` (saved from VESTA and accepted on the way, e.g. by a vendor's cloud, but the charger has not shown them yet: they may still arrive, or not, and reading them again tells; a save that ends like this is not a failure); `at`, when (RFC 3339); `restored: true` when they were kept from before the Hub last started and nothing has been read or saved since (the last known hours). The UI says it in plain words ("Hours read from the charger just now"). `enabled` always comes from the charger as it is now.
  - `set_charging_schedule { enabled, windows }` stores the windows and switches the schedule on or off in one go. It needs `features.charging_schedule.editable` and windows that fit (1 to `max_windows`, each with at least one day and no day twice, every day when the charger has no `weekdays`, start ≠ end, past midnight only with `overnight`); the Hub answers `unsupported` otherwise. It is a **slow** command: the Hub and the screens wait 20 s instead of 5 s.
  - `refresh_charging_schedule` reads the hours from the charger once, so the screen shows the ones set on it now (e.g. changed in the charger's own app). It needs `features.charging_schedule.refreshable`. The UI sends it **only when someone asks**: when the hours editor opens, never on a timer; a driver may answer from its last read when asked again within moments (the V2C driver: at most one read per 30 s). It changes nothing on the charger, is not sensitive, and is **slow** (it may go through the internet). The UI sends it quietly: a failure shows as a note next to the last known hours, not as an error message.
- A charger and the meters it reads (grid, house, solar, battery) are **endpoints of one device**: a charger widget finds its meters among its sibling endpoints by `role`.
- `power_meter.limit_w` is the most power the connection may draw (the contracted power on a `grid` meter). It is informative only: VESTA never enforces it; the devices that do keep doing it.
- `power_meter.energy_wh` is omitted when the device only measures power (no invented counters).
  A counter that resets (e.g. "energy since the device last reported to its cloud") is not a
  lifetime counter and is not reported as one.
- `power_meter.voltage_v` and `current_a` are what the meter measures right now, when it does.
- `on_off.features.read_only: true` means VESTA only watches the switch (the device is set up for
  monitoring only): the Hub answers `unsupported` to `on`, `off` and `toggle`, and the UI shows the
  state without a switch. Without `features` (the usual case) it can be switched.
- `robot_vacuum` (Matter: RVC Operational State and RVC Run Mode): `start` starts cleaning, or
  carries on after a pause; `pause`; `return_to_dock` sends it back to charge. Each needs its
  feature; a robot set up for monitoring only reports them all `false`. `status`: `docked` (on
  the dock, charged), `charging`, `cleaning` (also on its way to clean a spot), `paused`,
  `returning` (to the dock), `idle` (off the dock and not cleaning, e.g. standing by or asleep),
  `error` (stuck or needs attention). Unknown device states are not mapped to any status (the
  state stays unknown). `cleaned_area_m2` and `cleaning_duration_s` describe the current or last
  cleaning. Its charge is a `battery` capability on the same endpoint; `low` is at 20 % or less.
- Battery sensors (a `sensor` endpoint with `contact`, `occupancy`, `temperature`, `humidity`
  and `battery`) speak only now and then, and when something happens. Their driver reports the
  device `online` only while it heard the sensor recently enough for its kind (e.g. within 12 h
  for a door sensor documented to speak at least every 6 h): a door nobody has heard from for
  longer is shown as unavailable, never as closed. `battery.low` is at 20 % or less, as above.
  A motion sensor's `occupancy` going from `false` to `true` also sends `occupancy.detected`
  (with the time the sensor was heard). See the Shelly driver's README, "Battery sensors".

## Units & Conventions
- Percent: integers `0–100`. Color temperature: Kelvin (not mireds). Hue: degrees `0–360`. Power: W. Energy: Wh. Temperature: °C. Durations: ms. Current: A.
- Time of day: `"HH:MM"`, 24-hour clock (`"00:00"`–`"23:59"`), the home's local time (Matter: minutes past midnight). Days of the week: `monday` … `sunday`.
- Cover position: `100` = fully open, `0` = fully closed. (Matter's lift percentage is inverted; the bridge converts.)
- Power sign follows the meter `role`'s natural direction: `grid` positive = importing, negative = exporting; `solar` positive = producing; `load`/`ev` positive = consuming; `house` (the whole home, sub-metered loads such as the EV charger included) positive = consuming; `battery` positive = discharging (supplying the home), negative = charging.
- Drivers convert vendor units (e.g. brightness `10–1000` → `0–100`). Rounding is the driver's job, never the frontend's.

## Commands
- Commands target one endpoint and one capability.
- Wire shape:
  ```json
  { "type": "command", "request_id": "c-42", "target": "living_room_fan/light",
    "command": { "capability": "level", "action": "set", "level": 50, "transition_ms": 300 },
    "confirmed": false }
  ```
- `confirmed` (default `false`) is `true` only after the user explicitly confirmed a sensitive command (see below).
- Lifecycle: the frontend shows the change as **pending** immediately, the Hub forwards it to the driver, and the pending state resolves when the driver reports the new state. If no confirmation arrives before the timeout (default 5 s; 20 s for slow commands such as `ev_charger.set_charging_schedule` and `ev_charger.refresh_charging_schedule`, which may go through the internet), the UI reverts and shows an error. While a command is on its way, the control that sent it is busy and refuses to send it again.
- Saving a charger's hours (a slow command):
  ```json
  { "type": "command", "request_id": "c-44", "target": "car_charger/charger",
    "command": { "capability": "ev_charger", "action": "set_charging_schedule", "enabled": true,
                 "windows": [{ "start": "22:00", "end": "06:00", "days": ["saturday", "sunday"] }] },
    "confirmed": false }
  ```
- Reading a charger's hours when someone opens the hours editor (also slow; it changes nothing on the charger):
  ```json
  { "type": "command", "request_id": "c-45", "target": "car_charger/charger",
    "command": { "capability": "ev_charger", "action": "refresh_charging_schedule" }, "confirmed": false }
  ```
- Result: the Hub answers every command with a `command_result`. `ok: true` means the device accepted it; `error` is present exactly when `ok` is `false`:
  ```json
  { "type": "command_result", "request_id": "c-42", "ok": false, "error": { "code": "rejected", "reason": "confirmation_required" } }
  ```
- Error `code`s: `unsupported`, `offline`, `timeout`, `rejected` (with `reason`: `not_allowed` for role/permission/time window, `confirmation_required` for a sensitive command sent without `"confirmed": true`), `device` (optional driver-specific `message` for diagnostics, never shown raw to users and never containing hosts, addresses or credentials).

### Sensitive Commands
`lock.unlock`, `lock.unlatch`, `trigger.fire`, `ev_charger.unlock` (anyone could charge afterwards), and `cover.open` / `cover.set_position` on endpoints that guard access to the home (`garage_door`, `gate`, `door`, `lock` — the types marked sensitive above) are **sensitive**:
- They require a role that allows them: admins and members ("someone who lives here"); a command from a role that does not allow it is `rejected` with `not_allowed`, before `confirmed` is looked at. Guests may later be allowed specific targets and time windows; until that choice exists they may send no sensitive command at all (`crates/vesta-hub/src/access.rs`).
- For example, unlocking a charger after the person confirmed it:
  ```json
  { "type": "command", "request_id": "c-43", "target": "car_charger/charger",
    "command": { "capability": "ev_charger", "action": "unlock" }, "confirmed": true }
  ```
- On mobile they require biometric confirmation (Face ID / fingerprint) before sending. The phone app shows the system's prompt, checks that the phone's faces and fingerprints are still those set up when it joined the home (a new one keeps doors shut from that phone until the settings PIN is typed on it at home; [`away-from-home.md`](away-from-home.md), section 3, "The fix"), and only then sends the command itself as `POST /api/v1/commands` (the same request, answered with its `command_result`) with the header `vesta-confirmed-by: biometrics` (`biometrics-or-code` if the phone's screen-lock code is ever allowed). Only the app's own code can send that header: the phone's proxy removes every `vesta-` header the page sends, and the Hub reads it only on a phone's link (`vesta_core::Confirmation`; [`away-from-home.md`](away-from-home.md), "Sensitive commands from away").
- Elsewhere (the wall panel, a computer, a browser) the request carries `"confirmed": true` after a "yes" on screen.
- From away (a phone's connection through the home's endpoint for away), a "yes" on screen is not enough: the Hub refuses with `rejected` / `phone_prompt_required` unless the phone's own prompt confirmed it with a face or a finger (`biometrics`; not the phone's code), and with `at_home_only` whenever an admin keeps doors for use at home ("Open doors only at home"; [`away-from-home.md`](away-from-home.md), section 3).
- The Hub enforces this (role check, and `rejected` / `confirmation_required` without a confirmation); the frontend only provides the confirmation UX. The phone's prompt is the app's word: the Hub cannot verify it until a hardware-bound confirmation exists.

### Scenes
A scene is a saved list of commands with a name ("Good night"). Activating it sends each command **once**, through the same path as any other command (with the caller's role) and never confirmed, so nothing sensitive can be part of one; the Hub keeps no "expected state" and never re-sends anything. Scenes are built by the Hub from the endpoints' current state (`Capabilities::restore_commands`), never written by hand. Rules, routes and storage: [`scenes.md`](scenes.md).

## Events
- Events are instantaneous facts, not state: `doorbell.pressed`, `occupancy.detected`.
- Shape:
  ```json
  { "type": "event", "target": "front_doorbell/main", "event": "doorbell.pressed", "at": "2026-01-01T12:00:00Z" }
  ```
- Dashboards reference events as `{ "target": ..., "event": ... }`, e.g. to wake the panel.

## Availability
- Each device reports `online: bool` and `last_seen`. Offline devices keep their last state but widgets render as unavailable.
- `last_seen` is when the Hub last heard from the device (its last state, event or "online"), unless its driver says when the device itself was last heard: a device that speaks only now and then, heard through another (a battery sensor), whose driver sends `availability` with `last_seen` (`EventSink::availability_heard`). From then on that device's `last_seen` is only what its driver says, kept while it is not responding, and every new value is sent to clients in an `availability` message.

## Sensors on screen (to build)

No screen shows a `sensor` endpoint yet, and the interface is being redesigned. What its tile
and its line in the list of things will need, so building them on the new design is short:

**Calls.** Nothing new: the snapshot (`devices[].online`, `last_seen`, each capability's `state`),
`state`, `availability` and `event` messages, renaming and rooms through `PATCH
/api/v1/devices/{id}`, removing through `DELETE` (as for any thing). A sensor takes no
commands. `occupancy.detected` is an event a dashboard can wake the screen on.

**The tile** (wall-first: large, high contrast; semantic colours only):

| Capability | Main line (en) | (es) | Notes |
|---|---|---|---|
| `contact` | "Open" / "Closed" | «Abierta» / «Cerrada» | The thing's name says what (a door, a window: both feminine in Spanish). Open stands out (accent), closed is calm. Icons `door-open` / `door-closed`. |
| `occupancy` | "Movement" / "No movement" | «Movimiento» / «Sin movimiento» | Movement stands out while it lasts. |
| `temperature` (+ `humidity`) | "21.5 °C" (· "45 %") | «21,5 °C» (· «45 %») | One decimal, the language's decimal mark. |
| `humidity` alone | "45 % humidity" | «45 % de humedad» | |
| no state yet | "—" | «—» | Online but this value not heard yet. |

Below it, as needed:

| When | en | es |
|---|---|---|
| `battery.low` | "Battery low" (details: "Battery low: {{percent}}%", the existing string) | «Batería baja» (detalles: «Batería baja: {{percent}} %») |
| not `online` | "Not responding" (the existing string) and the next line | «No responde» y la línea siguiente |
| last heard, 1 h or more ago, or not responding | "Last heard just now" / "Last heard {{value}} min ago" / "Last heard {{value}} h ago" / "Last heard yesterday" / "Last heard {{value}} days ago" / "Last heard on {{date}}" | «Última señal hace un momento» / «Última señal hace {{value}} min» / «Última señal hace {{value}} h» / «Última señal ayer» / «Última señal hace {{value}} días» / «Última señal el {{date}}» |
| not responding, in its details | "Check its battery, and that it is not too far away." | «Comprueba su batería y que no esté demasiado lejos.» |

**Its line in the list of things** (Settings → "Things in your home"): the name, the room, and one
summary: "Closed · Battery 95%" / «Cerrada · Batería 95 %»; "Movement · Battery low: 15%" /
«Movimiento · Batería baja: 15 %»; "21.5 °C · 45 %" / «21,5 °C · 45 %»; not responding: "Not
responding · Last heard 13 h ago" / «No responde · Última señal hace 13 h». Its kind (`sensor`)
gives its icon.

**"Last heard" comes from `last_seen`.** A battery sensor's driver says when it was last heard
(`availability` with `last_seen`, see *Availability*), so right after the Hub starts a door last
heard 3 h ago shows "Last heard 3 h ago", not "just now". The tile reads the device's `last_seen`
from the snapshot and keeps it current from each `availability` message (which also comes while
the sensor is not responding); it counts "ago" from the screen's own clock, once a minute. No
`last_seen` (never heard): no line.

## Pairing a new sensor on screen (to build)

A battery sensor that is not paired with any device of the home yet can be paired from the panel
through an app whose flow does it (the Shelly driver's "Shelly BLU", its README). It runs on the
existing "Connect an app" seam (`AccountStep`), so today's generic screens can already drive it;
the new design should give it its own way in and these states:

| State | What the panel shows (en) | (es) | Calls |
|---|---|---|---|
| Way in | "Add a sensor" (and, under it, the app's summary) | «Añadir un sensor» | `GET /api/v1/accounts` (the app's `id`, `name`, `summary`) |
| Looking (`working`, about 35 s) | the app's title as is: "Press your sensor's button now (a door sensor: open and close the door). Listening near your Shelly devices…", a 30-second countdown, "Cancel" | «Pulsa ahora el botón de tu sensor (uno de puerta: abre y cierra la puerta). Escuchando cerca de tus dispositivos Shelly…», «Cancelar» | `POST /api/v1/accounts/{id}/sessions`, then `GET /api/v1/account-sessions/{session}` every second or two |
| The list (`review`) | each sensor heard, the strongest signal first (the app's order: keep it): its name, the sensor icon; ready ones can be chosen; the others greyed, with their **`note`** under the name ("It is locked with a code. Pair it once with the Shelly app, then find it here with “Shelly”.", "A button: VESTA cannot show its presses yet.", "VESTA does not know this kind of sensor yet."); "Add" | the `note` in Spanish as given; «Añadir» | `POST /api/v1/account-sessions/{session}/add` with the chosen ids |
| Pairing (the add, up to about 15 s per sensor) | "Pairing…" | «Emparejando…» | the same request, still running |
| Done | "{{name}} is in your home." (several: "{{n}} sensors are in your home."), then its tile | «{{name}} ya está en tu casa.» («{{n}} sensores ya están en tu casa.») | the Hub sends a fresh `snapshot` |
| Done, some not (`added` is less than the number chosen) | "{{n}} of {{m}} are in your home. Add the others again: it carries on where it stopped." | «{{n}} de {{m}} ya están en tu casa. Vuelve a añadir los demás: sigue donde se quedó.» | the same |
| Nothing heard (`failed`, `nothing_found`) | "No new sensor was heard. Press its button again, close to a device of your home that can listen, and try again." | «No se ha oído ningún sensor nuevo. Pulsa otra vez su botón, cerca de un dispositivo de tu casa que pueda escuchar, y vuelve a intentarlo.» | — |
| Could not pair (`failed`, `other`) | "It could not be paired. Try again: it carries on where it stopped." | «No se ha podido emparejar. Vuelve a intentarlo: sigue donde se quedó.» | — |

`FoundThing.note` (optional, `LocalizedText`) is the app's sentence about one thing it found, when
the person can do something about it; plain words, never an address or a key. The list shows it
for any app that gives one.

## Not modelled yet: button presses, light and tilt

Battery sensors report a few things no capability holds. Nothing is invented in passing; each
is a decision:

- **Button presses** (a BLU button, and the button on a door, motion or temperature sensor).
  BTHome reports press, double, triple, long press (and long double, long triple) per button;
  a device that hears it passes them on as events with the button's index. Matter models a
  button as a *Switch* cluster with momentary-switch events. A VESTA shape that fits today's
  event messages (no payload): **one endpoint per button**, a new endpoint type `button`, a new
  capability `button` with features `{ double: bool, triple: bool, long: bool }`, no state, and
  events `button.pressed`, `button.double_pressed`, `button.triple_pressed`,
  `button.long_pressed`. What it is for needs deciding too: running a scene on a press needs
  rules, which VESTA does not have yet. (A device of that brand can also switch its own relay
  from a button by itself, without VESTA: the safe way for a light.)
- **Light** (lux, `illuminance`, from door and motion sensors; or only "dark / twilight /
  bright", `light level`). Matter: *IlluminanceMeasurement*. A capability `illuminance` with
  state `{ lux?: number, level?: dark | twilight | bright }`, shown as a small line ("Bright" /
  «Luminoso»), and useful later for "only at night" rules.
- **Tilt** (a door/window sensor's angle from closed, so a window tilted open differs from one
  wide open). Matter: none (a closure's position). An optional `tilt_deg` in `contact`'s state,
  shown as "Tilted" / «Inclinada» when above a few degrees.

## WebSocket Messages (sketch)
- Server → client: `snapshot` (`devices`: all devices), `state` (`target`, `capability`, `state`), `event`, `availability` (`device_id`, `online`, `last_seen?`: see *Availability*), `command_result` (`request_id`, `ok`, `error` when not ok), `dashboard_changed` (`revision`).
- Client → server: `command`.
- On connect, reconnect, or `RecvError::Lagged` on the Hub side, the client receives a fresh `snapshot`.
- `state` always carries the capability's full state, e.g. a charger waiting for its charging hours:
  ```json
  { "type": "state", "target": "car_charger/charger", "capability": "ev_charger",
    "state": { "status": "waiting", "waiting_for": "schedule", "power_w": 0.0, "session_energy_wh": 0.0,
               "current_a": 16.0, "auto_current": false, "locked": false, "schedule_enabled": true } }
  ```
  or a light:
  ```json
  { "type": "state", "target": "living_room_fan/light", "capability": "level", "state": { "level": 80 } }
  ```
- `availability`:
  ```json
  { "type": "availability", "device_id": "living_room_fan", "online": false }
  ```
  or a battery sensor that stopped responding, with when it was last heard:
  ```json
  { "type": "availability", "device_id": "front_door", "online": false, "last_seen": "2026-12-01T03:15:00Z" }
  ```
- `dashboard_changed` is sent to every session when the dashboard was saved (from any screen or phone). `revision` is the new `ETag` of `GET /api/v1/dashboard` without the quotes; screens that are not being edited reload the dashboard unless they already show that revision. A screen in edit mode keeps its draft, and saving it then fails with `412` (see *Dashboard Editing*). It is not part of the snapshot: clients load the dashboard over HTTP on every (re)connect.
  ```json
  { "type": "dashboard_changed", "revision": "5f2c9a0e7b1d4c38" }
  ```
- Types are defined once in `vesta-core` and exported to TypeScript (`web/src/api/generated/`, regenerated by `cargo test -p vesta-core`).
- Hub handling of bad input:
  - A command for an unknown target, or for a capability the endpoint does not have, gets `unsupported`.
  - Malformed or unparseable client messages (no usable `request_id`) are dropped and logged at `debug`; the connection stays open.
  - `request_id` is limited to 64 characters; longer ids are treated as malformed.

## Dashboard Editing
The dashboard (`dashboard.json`) is edited from the UI only; people never see JSON. The Hub stores it and tells every screen when it changes.

- `GET /api/v1/dashboard` returns the dashboard with an `ETag` (a hash of its content).
- `PUT /api/v1/dashboard` replaces it. The body is a full `Dashboard` (`Content-Type: application/json`, at most 256 KiB) and the request must carry `If-Match` with the `ETag` the edit started from, so two people editing at once never silently overwrite each other.

| Status | Meaning |
|---|---|
| `200` | Saved. The body is the stored dashboard, `ETag` its new revision; every session gets `dashboard_changed`. |
| `400` / `422` | Not JSON / not a valid dashboard (`schema_version`, unique `snake_case` page ids, non-empty titles, `1..=12` columns, spans that fit the grid, well-formed targets). Unknown targets and widget types are accepted (a device may be offline, a newer screen may know the widget) and logged. |
| `412` | Stale: someone else saved first. The response carries the current `ETag`; the screen reloads and tells the person in plain words. |
| `415` | The body is not `application/json`. |
| `428` | `If-Match` is missing. |
| `500` | The Hub could not store it; nothing changed. |

- Storage is atomic: a temporary file next to `dashboard.json`, flushed to disk, then renamed over it. `vesta-hubd --dev` keeps edits in memory only (a restart resets the simulated home).
- Editing will be **Admin-only** once pairing and roles exist (the Hub checks the role before `PUT`, answering `403`).

## Rust Shape (sketch)

```rust
#[async_trait]
pub trait DeviceDriver: Send + Sync {
    /// Endpoints, types, capabilities and features. Reported by the driver.
    fn describe(&self) -> DeviceDescriptor;
    /// Execute a typed command on one endpoint.
    async fn execute(&self, endpoint: &EndpointId, cmd: Command) -> Result<(), DriverError>;
    /// Driver loop (polling or push subscription). Publishes state and events.
    async fn run(&self, sink: EventSink) -> Result<(), DriverError>;
}

pub enum Command {
    OnOff(OnOffCommand),               // On, Off, Toggle
    Level(LevelCommand),               // Set { level, transition_ms }
    ColorTemperature(ColorTemperatureCommand),
    Color(ColorCommand),
    Cover(CoverCommand),               // Open, Close, Stop, SetPosition { position }
    Fan(FanCommand),                   // SetSpeed { speed }, SetDirection { direction }
    Lock(LockCommand),                 // Lock, Unlock, Unlatch
    Trigger(TriggerCommand),           // Fire
    EvCharger(EvChargerCommand),       // Pause, Resume, SetCurrent { amps }, SetMode { mode }, Lock, Unlock,
                                       // SetSchedule { enabled }, SetChargingSchedule { enabled, windows },
                                       // RefreshChargingSchedule
    RobotVacuum(RobotVacuumCommand),   // Start, Pause, ReturnToDock
}
```

Drivers return `DriverError::Unsupported` for commands they cannot execute. Routing a frontend command is a single `match`; testing a driver is feeding it commands and asserting the mocked I/O.

`EventSink` is bound to one device and feeds the Hub's device runtime through a bounded channel (no update is dropped before the snapshot cache records it). The runtime then fans updates out to clients over the `EventBus` (`tokio::sync::broadcast`), where a lagging subscriber gets a fresh snapshot instead.

Drivers are built by a factory in `vesta-drivers` from the device's driver `config` and a `DriverContext`, which carries the device's **driver state** (`vesta_core::driver_state`):

```rust
#[async_trait]
pub trait DriverState: Send + Sync {
    /// The value stored under `key`, if any (state that could not be read was logged and dropped).
    fn get(&self, key: &StateKey) -> Option<serde_json::Value>;
    /// Stores `value` durably before returning (`null` removes it). Refuses secret-like fields.
    async fn set(&self, key: &StateKey, value: serde_json::Value) -> Result<(), DriverError>;
}
```

- It is for what a device cannot tell VESTA again after a restart, e.g. a charger's last known hours when they are only read on request. Bound to one device (one namespace each), values are JSON under short `snake_case` keys (dots allowed for namespacing, at most 64 bytes).
- **Never secrets**: no API keys, local keys, passwords or tokens. Values whose fields are named like a secret are refused when written and dropped when read; drivers store device data only.
- The Hub keeps it in one JSON file per device (`<state-dir>/<device_id>.json`, `{ "schema_version": 1, "values": { ... } }`, written atomically like `dashboard.json`), or in memory (`vesta-hubd --dev`, tests). A file that cannot be read is logged and ignored; it never stops the Hub or the device, so a driver must work without its state.

## Configuration Overrides
`config.json` holds driver connection settings and optional presentation overrides per endpoint. It never declares capabilities.

```json
{
  "id": "front_door_strike",
  "name": "Front Door",
  "driver": "shelly",
  "config": { "host": "192.168.1.51", "relay_index": 0, "mode": "pulse", "pulse_ms": 1500 },
  "endpoints": { "main": { "type": "door" } }
}
```

## What the household can change

From the panel (Settings → "Things in your home"; `PATCH` and `DELETE /api/v1/devices/{id}`,
admins only, see `crates/vesta-hub/src/devices.rs`) the household changes how a thing is
*presented*, never what it can do:

| The household can | Saved in `config.json` as |
|---|---|
| Rename a thing. A thing with one part *is* that part: the part takes the name (an older name on the part is dropped). | the device's `name` |
| Rename each part of a thing with several (the fan, its light). | `endpoints.<id>.name` |
| Choose the room: one the home has, none, or a new one typed in any language. The thing and all its parts move there. | the device's `room`; a new room's name in `rooms` |
| Show a plain on/off part as a light, a plug or a switch ("this plug powers a lamp"). Only between `light`, `outlet` and `switch`, as shown and as the driver reports it. | `endpoints.<id>.type` (none when it is what the driver says) |
| Remove a thing from the home. Its loop stops; nothing is sent to the device, which keeps working with its own switch or app. Screens are not rewritten: a tile whose thing is gone says "Not in your home". | the entry is taken out of `devices` |

Names of things, parts and rooms follow the rule a phone's name follows (`vesta_core::text`):
kept as typed (trimmed), or refused when they are empty, too long (64 characters for a thing, 40
for a room) or hold a control character or one nobody can see (zero-width, text-reordering
marks), so one thing cannot be made to look like another in a list.

**A thing's settings.** Besides its presentation, a driver may let the household set a few
settings only the household can know: whether the home has solar panels, a key from a vendor's
website. These are switches and secrets, behind the settings PIN, saved in the device's
`config` and applied by starting the device again
([`device-settings.md`](device-settings.md)).

Only a driver reports, and nothing in the panel changes: which endpoints a device has, their
capabilities and features, their state, and every endpoint type outside that on/off trio. A
door, gate or lock (sensitive opening) is set by the installer in `config.json`, never from the
panel, so the panel can never make an opening command stop asking for confirmation. A meter's
`role` stays the installer's too.

**Rooms.** A room is an id on devices and endpoints and, optionally, a name of its own:

```json
{ "rooms": { "habitacion_de_invitados": { "name": "Habitación de invitados" } } }
```

`rooms` is optional and was added within `schema_version` 1 (an older file without it reads the
same; a room without an entry is named after its id: `living_room` → "Living room"). The
snapshot carries `rooms: [{ "id", "name" }]` for every room something is in, so screens never
show an id. A room typed in the panel is the home's room of that name if there is one (case and
spaces aside); otherwise the hub makes an id from the name (`habitacion_de_invitados`; `room`,
`room_2`, … for names in other scripts) and saves the name. A room with nothing left in it keeps
its saved name but is no longer offered; typed again, it is the same room.

**Saving.** Like adding a device (see [`accounts.md`](accounts.md)): saved through the home's
`ConfigStore` first, then live, and every WebSocket session gets a fresh snapshot; a failed save
changes nothing. `JsonConfigStore` edits only that device's entry (and `rooms`) and keeps every
other byte of a file laid out the usual way; otherwise it writes the same content again. The file
stays owner-only and is replaced atomically.

## Matter Mapping (reference)

| VESTA | Matter cluster |
|---|---|
| `on_off` | OnOff |
| `level` | LevelControl |
| `color_temperature`, `color` | ColorControl |
| `cover` | WindowCovering (closures in newer spec versions) |
| `fan` | FanControl |
| `lock` | DoorLock |
| `occupancy` | OccupancySensing |
| `contact` | BooleanState |
| `temperature` | TemperatureMeasurement |
| `humidity` | RelativeHumidityMeasurement |
| `power_meter` | ElectricalPowerMeasurement, ElectricalEnergyMeasurement |
| `ev_charger` charging hours (`charging_schedule`) | no equivalent (EnergyEVSE `ChargingTargetSchedules` are targets, not windows); a bridge exposes `schedule_enabled` only |
| `ev_charger` | EnergyEVSE (`State`, `SupplyState`, `SessionDuration`, `SessionEnergyCharged`, `MinimumChargeCurrent` / `MaximumChargeCurrent`, `CircuitCapacity` for the hardware maximum; `pause`/`resume` ↔ `Disable` / `EnableCharging`), EnergyEVSEMode for `mode` (Manual, TimeOfUse, SolarCharging), ElectricalPowerMeasurement for power and per-phase current; `lock` has no EVSE equivalent |
| `battery` | PowerSource |
| `robot_vacuum` | RVC Operational State (`docked` ↔ Docked, `charging` ↔ Charging, `cleaning` ↔ Running, `paused` ↔ Paused, `returning` ↔ SeekingCharger, `idle` ↔ Stopped, `error` ↔ Error; `start`/`pause`/`return_to_dock` ↔ Resume / Pause / GoHome), RVC Run Mode (Idle, Cleaning) |
| `on_off.features.read_only` | no Matter equivalent (a bridge exposes such an endpoint without the OnOff commands) |
| `trigger`, `camera`, `doorbell` | to be decided (depends on Matter version support) |

## Versioning
- Adding a capability, a feature, or an optional state field is backwards compatible.
- Renaming or removing anything is a breaking change and bumps `schema_version`.

## Driver Guidance
- Report features honestly; if the hardware can't report position, set `position: false`.
- When a value can only be read through a slow or limited path (e.g. a cloud with a daily quota), read it only when someone asks (a `refresh_*` command sent by the UI), never on a timer; answer repeated asks from the last read for a while, keep the last known value in the driver state, and say where it came from and when.
- Vendor-specific mappings (e.g. Tuya data points per product category) stay inside the driver crate, with fixtures for each supported category.
