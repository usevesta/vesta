# vesta-driver-v2c

VESTA driver for **V2C Trydan** EV chargers, over the charger's local HTTP API. It is the only
crate in VESTA that knows the brand: the Hub and the wall panel see an `ev_charger` endpoint and
`power_meter` endpoints (see `docs/architecture/capabilities.md`).

Everything runs on the local network, with one optional exception: with a `cloud_api_key`, the
household can see and change the charger's **charging hours** from the panel. They are stored in
the charger through V2C's cloud at the moment someone saves them, and read from it when someone
opens the hours editor (at most once per 30 s); never on a timer (see
[Charging hours](#charging-hours)).

Enabled with the `v2c` feature of `vesta-drivers` (on in `vesta-hubd` and in the app's `hub`
feature). Config key: `"driver": "v2c"`.

## What the household gets

| Endpoint | Type | What it shows | What it can do |
|---|---|---|---|
| `charger` | `ev_charger` | status in plain words, power to the car, this charge (energy, time), set and measured current, mode, locked, charging hours (on/off; with a `cloud_api_key`, the hours themselves, as last read or saved, with where from and when) | pause / resume, charging current, solar modes (solar installs), lock / unlock, charging hours on / off; with a `cloud_api_key`, read the hours set on the charger and change them (start, end, days; two time windows) |
| `grid` | `meter` (`grid`) | import (+) / export (−), contracted power as `limit_w` | — |
| `house` | `meter` (`house`) | the whole home's consumption, car included | — |
| `solar` | `meter` (`solar`) | solar production (only with `meters.solar`) | — |
| `battery` | `meter` (`battery`) | home battery (only with `meters.battery`) | — |

## Adding it from the panel

Settings → **Connect an app** → **V2C** (`src/account.rs`, the "connect an app" seam of
[`docs/architecture/accounts.md`](../../../docs/architecture/accounts.md)). Nothing to sign in
to and nothing to type: VESTA looks for chargers on the home network, lists what it found, and
adds the chosen ones as ordinary entries. Nobody edits `config.json` (AGENTS.md rule 5).

**How it looks.** The charger does not announce itself, as far as any source says:

- V2C's documents mention no announcement on the network: the API sheet, the
  `Trydan_Modbus_TCP` README (re-checked 2026-11: nothing on multicast DNS or finding the charger).
- Integrations ask for the address: Home Assistant's `v2c` integration (`manifest.json`
  declares no `zeroconf`, `dhcp` or `ssdp`; its `config_flow.py` has only a user step with a
  required host), `pytrydan` (`IP_OF_TRYDAN`), evcc (a host field).

So VESTA asks, gently, with the request the driver makes every few seconds anyway:

- **Who is asked.** The chargers already in the home, at their saved addresses, then every other
  address of the hub's own network: its `/24`, found from the route this machine would use (a
  UDP socket that is connected and sends nothing), and only when that is a private network
  (`10/8`, `172.16/12`, `192.168/16`). A hub with a public address asks no one else's machines.
- **What is sent.** `GET /RealTimeData` to each, once per attempt: never a write, never another
  path. Only an answer with the charger's `ID` and `ChargeState` counts. Anything else at that
  path (a router's page, an error, other JSON, an answer over 64 KiB) is not a charger.
- **How gently.** 16 addresses at a time, 1 s to connect, 3 s to answer, the whole search cut off
  after 45 s. In practice it takes up to about 15 s, because most addresses have nobody to
  connect to. When the person leaves (closes the screen, the sign-in times out or is pushed
  out), the search stops.
- **What it costs on a large network.** The same as on a small one: at most 253 addresses (plus
  the home's own chargers, 300 at most), never the whole network. A `/16` home network is asked
  only around the hub. A charger outside the hub's `/24` (another subnet, behind a router that
  separates networks) is not found. The search then ends with "nothing to add", and only
  editing the config by hand adds it today.

**What it lists**, in order:

| Status | When |
|---|---|
| `ready` | A charger answered that the home does not have. Named "Car charger" (then "Car charger 2", …; the household can rename it). |
| `already_added` | A charger answered whose ID is one in the home: saved in its entry, or answered at its saved address. Listed under the home's name for it. |
| `not_found` | A charger in the home that did not answer this time ("check it is plugged in"). |

Nothing at all: "nothing to add" (`failed: nothing_found`). The same charger answering at two
addresses is listed once.

**What is added**: an ordinary entry, the same as one written by hand:

```json
{ "id": "car_charger", "name": "Car charger", "driver": "v2c",
  "config": { "host": "<the address it answered at>", "charger_id": "<its ID from the reading>" } }
```

The default readings (the grid and the house; see `meters` below) and the default behaviour:
not monitoring-only, and it follows the charger to a new address. With its ID saved, it finds
the charger again even when its address changed while VESTA was off. With the key (asked for
right after the charger is chosen, optional, see [The key from the panel](#the-key-from-the-panel)),
the entry also has `cloud_api_key` and the charging hours can be changed from the panel; without
it they are switched on and off from the panel and set in V2C's app.

**Solar panels and a home battery.** The charger cannot say whether the home has them. Its
readings for both are just 0 without them, and also at night or with the battery idle. So the
search does not guess, and does not ask during the search either. The household says so in the
charger's settings on the panel (Settings → Things in your home → the charger → **Settings**):
"Solar panels at home" and "A battery at home", **Yes / No**, behind the settings PIN
(`src/settings.rs`, [`docs/architecture/device-settings.md`](../../../docs/architecture/device-settings.md)).
Solar panels add the solar meter and the solar charging modes; a battery adds its meter. Until
someone says so, the charger shows the grid and the house only.

**Words.** The brand's name, the one-line summary and the "looking" title are the provider's,
in English and Spanish. Nothing on screen names an address, a network or an ID; the panel's
own words cover the statuses and "nothing to add".

**Never against the real network from a test.** There is a real charger on the network this is
developed on, so:

- Every test of the search asks pretend chargers on `127.0.0.1` (`src/mock.rs`; the `mock`
  feature for tests outside this crate).
- In this crate's tests, `begin` refuses to search the home network or any address that is not
  `127.0.0.1`. Two tests prove it panics before anything is sent.
- The hub-level test (`crates/vesta-drivers/tests/v2c_hub.rs`) gives the provider exactly two
  loopback addresses.
- `vesta-drivers`' own test reads the provider's name and never starts a search.
- A development hub (`vesta-hubd --dev`) does not offer it at all: the Hub offers real apps only
  where what they add is saved.
- The end-to-end suite runs `--dev`. Its one `--home` run opens only the made-up app.

**Limits.**

- A charger written by hand without its `charger_id`, which does not answer at its address
  during the search, cannot be recognised elsewhere. It shows as `not_found`, and the same charger
  at a new address as `ready`. Adding it would make a second entry for it: take the old one out
  in "Things in your home".
- Two chargers are told apart only by their order: they are named "Car charger" and "Car
  charger 2", and the household renames them after seeing which is which.

## Config

```json
{
  "id": "car_charger",
  "name": "Car Charger",
  "room": "garage",
  "driver": "v2c",
  "config": {
    "host": "192.0.2.10",
    "poll_interval_ms": 3000,
    "request_timeout_ms": 3000,
    "read_only": false,
    "meters": { "grid": true, "house": true, "solar": false, "battery": false },
    "rediscover": true,
    "charger_id": "ABC123",
    "cloud_api_key": "<only in the Hub's own config.json>"
  }
}
```

| Key | Default | Meaning |
|---|---|---|
| `host` | (required) | IPv4 address or host name, optionally `:port`. No scheme, no path. |
| `poll_interval_ms` | 3000 | Time between readings, 2000–60000. The charger answers slowly (up to ~2 s). |
| `request_timeout_ms` | 3000 | Per request, 500–4000 (below the Hub's 5 s command timeout). |
| `read_only` | `false` | Monitoring only: every control is hidden and no command is ever sent. |
| `meters` | grid + house | Which readings to show. The charger cannot tell whether its clamp, solar panels or a battery exist. `solar` also enables the solar charging modes. |
| `rediscover` | `true` | Follow the charger to a new address (see below). |
| `charger_id` | — | The charger's ID (shown in its app). Optional: learned from the first reading. |
| `cloud_api_key` | — | Optional. A key for V2C's cloud API, **only** to read and save charging hours from the panel. Put in, replaced and taken out from the panel ([The key from the panel](#the-key-from-the-panel)). A secret: see there. |

## Charging hours

The household can program charging from the panel: start time, end time, days, on/off. The
design follows AGENTS.md rule 7 (safe degradation): **the hours live in the charger**, which
follows them by itself, so charging keeps to them when VESTA, the panel or the internet are
down.

### What the APIs can do (research, 2026-11)

| | Local HTTP API | V2C cloud API |
|---|---|---|
| Switch the charger's timers on / off | yes: `Timer` (`/write/Timer=0/1`, read in `RealTimeData`) | — (not used) |
| Read the hours (start, end, days) | **no**: no key or Modbus register holds them | yes: `GET /device/reported` (documented endpoint, undocumented fields) |
| Write the hours | **no** | yes: `POST /device/timer` |
| Needs | the home network | internet, a V2C account and an API key |

- **Local API**: V2C's own API sheet (tabs "HTTP GET Requests", reviewed 14/07/26, and "RS485
  V2C Modbus", reviewed 04/05/26, linked from `github.com/V2Charge/Trydan_Modbus_TCP`) has only
  on/off flags for the timers: HTTP `Timer` ("1 Timers are ON; 0 Timers are OFF"), Modbus
  `WRITE_ADDRESS_PROMGRAM` 6012 and `READ_ADDRESS_PROMGRAM` 3020. No key or register holds start
  time, end time or days. The firmware notes up to 2.5.2
  (`v2charge.com/es/actualizaciones-trydan/`) add nothing about them to the HTTP API.
  `pytrydan` (MIT) and Home Assistant's `v2c` integration only switch `Timer` ("set on the
  mobile application"); evcc reads `Timer` and runs its own scheduling.
  A real Trydan on firmware 2.5.2 (read-only check of `RealTimeData`, 2026-11) reports `Timer`
  and no field with hours or days. **The hours cannot be set over the charger's local API**: V2C's
  own app sets them over Bluetooth, or through the cloud when away; on the home network it only
  does what the documented local API does. A hub on the network has no Bluetooth to the charger,
  so VESTA sets the hours through V2C's cloud (the owner's decision, 2026-11-30).
- **Cloud API** (`api.v2charge.com`, source `github.com/V2Charge/API-doc-v2c`, `openapi.yaml`):
  base `https://v2c.cloud/kong/v2c_service`, header `apikey: <key>` (missing or wrong: `401`),
  **1000 calls per day** per user (`RateLimit-Limit` / `RateLimit-Remaining` headers).
  `POST /device/timer?deviceId=<ID>&timerId=<n>` with
  `{"timeStart": "22:00", "timeEnd": "06:00", "daysOfWeek": "123"}` ("1=Monday … 7=Sunday");
  answers `200 "Command executed successfully"` (no body schema), `400`, `401`, `500`. No
  documented way to read, delete or disable one timer.
- **Reading the hours**: `openapi.yaml` documents `GET /device/reported` ("Retrieve Device Last
  Reported Status (Shadow)": "the last known status and data reported by the device", one required
  query parameter `deviceId`, answers `200`, `400`, `401`, `500`) but **no response schema**, so
  its fields are undocumented. V2C's own Telegram bot (`github.com/V2Charge/Bot-Telegram-V2C`,
  re-checked 2026-11): `src/api.js` sends exactly `GET /device/reported` with `params: { deviceId }`
  and the `apikey` header to `https://v2c.cloud/kong/v2c_service`, and uses the parsed JSON object
  as is; `src/callbacks/ScheduleInfo.js` reads `hourstart_00`, `minutestart_00`, `hourend_00`,
  `minuteend_00`, `daysofweek_00` (timer 1) and the same with `_01` (timer 2), treats
  `daysofweek = "8"` as "not set", reads the other `daysofweek` digits `1`…`7` as Monday…Sunday,
  and shows "nothing scheduled" when `programed` is `0`. The community `HomeAssistant-V2C-Cloud`
  integration (`custom_components/v2c_cloud/v2c_cloud.py`) notes that "some endpoints reply with
  json encoded as text/plain" and parses a `/device/reported` answer that arrives as a JSON
  string a second time; it never retries `429` ("every retry consumes quota").
- **Two timers**: "You can create up to 2 timers" (V2C's support pages on scheduling and on
  configuring V2C Cloud).
- **The hours are kept in the charger**: they can be programmed over Bluetooth alone, with no
  internet path, and the charger's top button toggles scheduled charging (V2C's V2C Cloud
  configuration guide; firmware 1.3.7 "Atajos en los botones: Lock y Programación de Carga").
  No V2C page says in so many words that timers keep running offline; this is an inference from
  those facts. The charger keeps its own clock (NTP, automatic time zone since firmware 1.5.2).
- **Field reports** (facts only): the community `HomeAssistant-V2C-Cloud` integration
  (`github.com/samuelebistoletti/HomeAssistant-V2C-Cloud`, MIT) notes a malformed
  `/device/timer` request "still returns HTTP 200" (its PR #55), never retries `429` (each retry
  spends quota), and takes the cloud's `deviceId` from `/pairings/me`, using it as the local `ID`.

### What VESTA relies on in the cloud's answers

Only these, and nothing else in the answer:

| Request | Field | Used as |
|---|---|---|
| `GET /device/reported?deviceId=<ID>` | `hourstart_0N`, `minutestart_0N`, `hourend_0N`, `minuteend_0N` (N = 0, 1; numbers or numeric strings) | start and end of timer N |
| | `daysofweek_0N` (string or number of digits `1`–`7`, Monday = 1) | its days; `"8"`: timer N is not set |
| | the object as JSON, or wrapped in a list or a `data` field, or as text inside a JSON string | (all accepted) |
| `POST /device/timer?deviceId=<ID>&timerId=0` | any `2xx` | the write to the first timer was accepted (then checked by the read above); VESTA never sends another `timerId` |

`programed` and every other field are ignored: whether the hours are on comes from the local
`Timer`. If the timer fields are missing, the read fails and nothing changes. On a real charger
the answer was a plain object with every value a string
([the first reading](#what-the-live-check-settled-2026-11-30)); the other forms stay
accepted.

### The design

- **Saving** (`set_charging_schedule`): **one window, into the first timer only** (`POST
  /device/timer`, `timerId` 0; `max_windows: 1`). That is the timer V2C's own app writes its
  active preset into, so the app's next change replaces VESTA's hours instead of adding to them,
  and VESTA never leaves hours in the charger that the app does not show. Then VESTA reads the
  copy back (`GET /device/reported`), because a `200` does not prove the charger took them, and
  switches the schedule on or off **locally** (`/write/Timer`).
- **The second timer is never written.** When it holds other hours (set on V2C's website, over
  Bluetooth, or by an older VESTA), they are read and shown under the first timer's
  (`state.charging_schedule.set_elsewhere`), with "The charger also follows these hours. They were
  set outside this screen and can only be changed there." The same hours in both timers show once.
  Why only one timer, and what would let VESTA write the second again: [`second-timer.md`](second-timer.md).
- **The read-back waits for the cloud's copy**, which lags: on a real charger (2026-11-30) a write
  showed between 0.2 s and 2.1 s after it was accepted, and the next between 2.1 s and 4.1 s. So
  the copy is read 1.5 s after the write and every 1.5 s after that, until the first timer shows
  the new hours (the second may hold anything); the last read starts 9 s after the write (the
  slowest seen shows by the third read, and reads go on to more than twice it), and never past the
  cloud's share of the command's time (13.5 s of 18 s; the Hub gives a slow command 20 s). At most
  **seven cloud calls per save** (one write, six reads); usually three or four. Well within the
  daily limit.
- **When the copy has not shown them by then** (or cannot be read: no answer, the daily limit, an
  answer without the timer fields), the save is **not** reported as failed: the write was
  accepted and the hours may still arrive. The schedule is switched on or off as asked, the hours
  are kept as **sent** (`origin.source: sent`), and the panel says so: "Hours sent from this screen
  just now. The charger hasn't confirmed them yet: open them again in a minute to check." Opening
  the hours reads the charger (after the usual 30 s), and the panel then shows what it really has.
  Only a write that is refused or gets no answer fails the save.
- **Reading** (`refresh_charging_schedule`, `refreshable: true`): the panel asks for it when
  someone opens the hours editor, and only then; nothing reads the cloud on a timer. One
  `GET /device/reported`, the same request as the read-back. **At most once per 30 s per
  charger**: asking sooner answers like the last read did (also when it failed, so a person
  tapping again does not spend the daily quota); a save's read-back counts as a read. The
  charger's hours, also those changed in V2C's app, then show on the panel. Nothing is written
  to the charger.
- **One cloud request at a time**: a read never races a save.
- **Where the hours came from**: the panel shows the hours with their source and time ("Hours
  read from the charger just now", "saved from this screen", "sent from this screen" and not
  confirmed yet), from `state.charging_schedule.origin`.
- **Kept across restarts**: the last known hours (windows, those set elsewhere, source, time) are
  kept in the device's state (one JSON file per device in the Hub's state folder; see `vesta-hubd
  --state-dir`) and restored at start, marked as the last known ones (`origin.restored`), with no
  cloud call. Only with a `cloud_api_key` and not `read_only`. The state never holds the key, the
  charger's ID or its address (a test checks); unreadable state is ignored, and so is state kept by
  an older VESTA that wrote both timers (which was which is not known).
- **Daily operation stays local**: reading the charger, pause/resume, current, lock, and switching
  the hours on and off never touch the cloud.
- **The cloud requests are a closed list** (`cloud::CloudRequest`: the timer write and
  `/device/reported`, for the read-back and the read on request). There is no way to reach the
  cloud's endpoints for the contracted power, dynamic power control, current limits or anything
  else; a test sends every command (and a read after each) and checks methods, paths, query
  keys and bodies. The live check's tool (`vesta-hubd v2c-hours`, [below](#the-live-check)) sends
  from the same list, and another test runs every mode of it against the same check.
- **Errors**: no internet, a wrong key (`401`/`403`) or the daily limit (`429`) when writing: the
  save fails, the panel says so in plain words, and nothing is switched on the charger. Once the
  writes were accepted, nothing the read-back finds is a failure (above). Each cloud request has
  5 s and the cloud part 13.5 s; the whole save, local write and fresh reading included, ends
  within 18 s (the Hub gives slow commands 20 s). A read that fails (same reasons, or an answer
  without the timer fields) changes nothing: the editor still opens with the last known hours
  and a gentle note asking whether the home's internet works. Errors never quote the key or the
  charger's ID.
- **Without a key**, the panel shows the schedule's on/off switch only, and the hours are set in
  V2C's app as before.

If VESTA, the panel or the internet stop working, the charger simply goes on following the hours
stored in it, with its schedule on or off as last set, and keeps its own power control. Nothing
in VESTA is needed for that.

**Not chosen: a schedule run by VESTA** (pausing and resuming the charger at the right times, as
evcc does). It needs no cloud, but if VESTA is off the charger would just follow its own
settings: with its timers off it charges whenever a car is plugged in, possibly at peak hours.
That breaks rule 7, so it is not implemented.

**The second timer**: V2C's app writes its active preset into the first timer only, so VESTA
writes only that one too (above). [`second-timer.md`](second-timer.md) says why, and lists the
steps that would show whether the second could ever be written safely.

### The key from the panel

**Saving hours from the panel has not been used on a real charger yet.** The key is put in from
the panel, and a household that does gets the hours editor.
[The live check](#what-the-live-check-settled-2026-11-30) (2026-11-30) confirmed the numbering
Save relies on (`timerId` 0 is the first timer) and found two things Save now allows for:
- the cloud's copy shows a write only after 2 to 4 s, so the read-back waits for it;
- V2C's app keeps its own presets and writes the active one into the first timer only, so Save
  writes only the first timer, and shows a second set elsewhere without touching it.

Reading the hours (opening the editor) and the key's check use only `GET /device/reported`, which
the live check has met on a real charger.

The key is made on the **v2c.cloud** website, not in the phone app. Sign in with the charger's
V2C account, then, as the website reads in each language:

| Website in | The way to the key |
|---|---|
| English | **User** (top left) → **API** → **Get Token** |
| Spanish | your own user (top left) → **API** → **Obtener Token** |

The panel's instructions quote those labels exactly as the website shows them, capitals
included, in quotation marks ("press “Get Token”", "después en «Obtener Token»"): a label the
person has to find on someone else's website or app is quoted as it is, even a word the
glossary keeps out of VESTA's own sentences. Everything around the quotes stays plain ("la
clave", never that word outside the quote). In Spanish the first step is the person's own user,
not a label, so the sentence says it ("Pulsa en tu usuario (arriba a la izquierda)") instead of
quoting it. A quoted label stays on one line on screen (no-break spaces), so «Obtener Token»
never breaks in two. The labels are written in one place (`src/settings.rs`, `SITE_*`), next to
the sentences that quote them (`key_help`); the live check's own message uses the same ones.

It goes in **two ways**, both brand-free on the Hub's side:

1. **While the charger is added** ("Connect an app" → V2C). After the charger is chosen, an
   optional step asks for it ("Change the charging hours from here too?"), with the website's
   steps and **Go on without it**. The step is the seam's `ask` with a new `skip` label, and the
   flow asks it through the new `more_to_ask`
   ([`accounts.md`](../../../docs/architecture/accounts.md)). Like the rest of "Connect an app", it
   takes no settings PIN: it only adds a charger the home does not have yet, and the key must be
   one the cloud takes for that charger.
2. **For a charger already in the home** (Settings → Things in your home → the charger →
   **Settings** → "Key to change the charging hours": **Add**, **Change**, **Remove**), for
   admins, behind the settings PIN. This is the driver's household settings
   ([`device-settings.md`](../../../docs/architecture/device-settings.md)). The Hub saves the
   charger's `config` and starts it again with the key: the driver reads the key only when it is
   built. A monitoring-only charger (`read_only`) has no key setting.

**Checked before it is saved**, both ways: one `GET /device/reported?deviceId=<ID>` with the key
(the closed list stays as it was). For an entry written by hand without its `charger_id`, the
charger is read once (`GET /RealTimeData`) to learn it, and the ID is saved with the key.

| The cloud | The panel says (flow · settings) | Saved |
|---|---|---|
| `2xx` | — | yes |
| `400`, `401`, `403`, `404` (a wrong key, or not this charger's account) | "That is not right. Check it and type it again." · "It was not accepted. Check that you copied all of it, and try again." | no |
| `429` (the daily limit) | "The app is taking no more requests from this home for now. Try again tomorrow." · "It cannot be checked again for now. Try again tomorrow. Nothing was changed." | no |
| no answer, `5xx`, the charger does not answer | "The app could not be reached. Check that your home has internet and try again." · "It could not be checked. Check that your home has internet, and try again. Nothing was changed." | no |

An unchecked key is never saved: with no internet, the household tries again later or goes on
without it.

**Taking it out** saves the entry without `cloud_api_key` and starts the charger again: the panel
goes back to switching the hours on and off, and the hours are set in V2C's app.

The key is a secret: whoever has it controls the charger through V2C's cloud. VESTA writes it in
one place only, the charger's entry in the Hub's own `config.json` (`0600`). Tests check it
appears in none of these:
- an answer or a WebSocket message (the panel only ever sees whether one is set);
- a log line or an error;
- the device's kept state;
- the browser's storage.

If it leaks, make a new one on v2c.cloud (the old one stops working) and put the new one in from
the panel.

**By hand** still works: the key in the charger's `config` as `"cloud_api_key"`, then restart the
Hub.

### The live check

Until 2026-11-30 the cloud part had only run against mocks. These were not known, and the live
check answers them. On 2026-11-30 [it answered](#what-the-live-check-settled-2026-11-30) #1,
#2 and #5, #4 for one charger and #3 in part; #6 is still open:

| # | Not known | Answered by |
|---|---|---|
| 1 | Whether the cloud numbers the timers 0/1 or 1/2 (`timerId`). VESTA uses 0 and 1 (V2C's only example uses `1`; the fields end in `_00`/`_01`; a community client says "0 or 1"). | step 3 |
| 2 | How long after an accepted write `/device/reported` (the cloud's copy, its "shadow") shows it. The driver now reads it until it shows the hours, for 9 s at most ([The design](#the-design)). | step 3 |
| 3 | How quickly hours changed in V2C's app or website reach the copy, and whether hours set over Bluetooth alone reach it at all. | steps 3 and 4 |
| 4 | Whether the cloud's `deviceId` is always the charger's local `ID`. | step 2 |
| 5 | How the cloud's answer is shaped, and how it shows a timer that is not set (the driver expects `daysofweek` `"8"`). | step 2 |
| 6 | Which days a window past midnight belongs to (VESTA's model: the days it starts on). No API says. | step 5 |

The tool is `vesta-hubd v2c-hours` (`src/hours_check/`; with cargo: `cargo run -p vesta-hubd --
v2c-hours …`). It sends exactly what the driver may send: `GET /device/reported`, `POST
/device/timer` (also with `timerId` 2, to test the 1/2 numbering) and the local `GET
/RealTimeData`. Never a local write: it never touches the charger's schedule switch. It reads the
key from the hub's config file only (never from the command line), and nothing it prints or saves
holds the key, the charger's ID, its address, the network's name, or any value of the cloud's
answer but the timers' hours and days. Ctrl-C stops it at the next step (a request already sent is
finished first) and it says what, if anything, is left to set right. Exit status: 0 done, 1
stopped with nothing left changed, 2 something is or may be left changed on the charger (the last
lines say what and how to set it right).

**1. Before you start.**

- Make the key on the v2c.cloud website ([The key from the panel](#the-key-from-the-panel)) and
  put it in from the panel, or by hand in the hub's own `config.json` (a home kept with
  `--home DIR`: `DIR/config.json`), in the charger's `config`, as `"cloud_api_key"`. Never on the
  command line, never in a chat or a screenshot.
- Run the tool on a computer on the home network (it reads the charger locally) with internet.
- Have V2C's website (v2c.cloud, "Programar carga") or V2C's app open next to it.
- Nobody saves charging hours from the panel while the tool runs (step 6 comes last).

**2. The reading** (changes nothing; one cloud call):

```sh
vesta-hubd v2c-hours --config <config.json> --save-shape reported-shape.json
```

It says, in plain sentences: whether the charger answers and whether its schedule is switched on
(the local `Timer`); whether the cloud accepted the key; whether it knows the charger by the ID
the charger reports locally (#4); how its answer is shaped and which of the fields the driver
relies on are there (#5); each timer as the driver understands it, and its fields exactly as the
cloud sent them; how many calls are left today. `reported-shape.json` is the answer with every
value replaced by its type (#5). Compare the timers with V2C's website: same hours, same days?
Which of the website's timers is the one the tool calls the first (`_00`)? A timer the website
shows with no day selected and 00:00 to 00:00 should read "not set".

| It says | Meaning, what to do |
|---|---|
| "did not accept the key (HTTP 401)" | Make a new key on v2c.cloud (the old one stops working) and put it in the config. |
| "daily limit is reached (HTTP 429)" | 1000 calls a day per account: try tomorrow. |
| "could not be reached (no internet?)" | This computer has no internet, or the cloud is down. |
| "answered HTTP 400 for the ID the charger reports" | #4 is "no" (or something else is wrong): send the output back. |
| "none of the 10 timer fields" | The answer is not what the driver expects: send the output and the shape. |
| "did not answer on the home network" | Same network as the charger? It drops now and then: try again. |

**3. The write experiment** (writes, only after you type a word; at most a few dozen calls):

```sh
vesta-hubd v2c-hours --config <config.json> --write-experiment
```

It reads first (as in step 2), shows exactly what it will write and what happens next, and asks
you to type a word. Anything else, or Ctrl-C, stops with nothing written. Right after you type it,
it reads the timers once more: if they changed meanwhile (in V2C's app), nothing is written. After
each write it
reads the copy again and again (for up to 2 min, `--wait`). If the copy shows exactly what one
numbering predicts, that is #1, and how long it took is #2. If it shows anything else (nothing,
both timers, other hours or days), it stops, writes nothing more, and says what may be left and
how to set it right; the last line says what is left.

*a) No timer is set.* The experiment **does not run**, and writes nothing. It used to store one
timer (`timerId` 1, 00:00 to 23:59, every day, only with the schedule off) so that one write would
answer #1 under either numbering, and the person then cleared it on the website. #1 is answered
(0/1, 2026-11-30): that write would now land in the **second** timer, which VESTA never writes
and V2C's app never shows. It says so, and how to get a timer set: activate a preset in V2C's app
(one tap), or set one on the website, then run it again as case *b*, which moves that timer by a
minute and puts it back itself.

*b) Timers are set.* You type `change`. It moves the end of one timer by one minute and puts it
back with the same `timerId`. Two timers with the same hours: `timerId` 1 (lands in one of them
either way). Otherwise `timerId` 0 (the first timer under 0/1; no such timer under 1/2, which the
cloud should refuse), and only if the cloud refuses that outright, `timerId` 2 for the second.
A minute more or less is harmless, so this runs with the schedule on too. If it stops early, its
last lines say which timer may end a minute off and the hours before: set them back in V2C's app,
then press Enter and it reads until the copy shows them. If the write never showed at all, it
says so and asks you to run the reading again in a few minutes instead (the copy shows the hours
as before, so reading until it does would prove nothing).

**4. The watch** (optional, for #3; writes nothing):

```sh
vesta-hubd v2c-hours --config <config.json> --watch [--every 30] [--times 20]
```

It says how many of the day's calls it will spend (`--times`, at most 120, never more often than
every 10 s), then asks you to press Enter the moment you save new hours in V2C's app, and says
when the copy showed them and after how long. To check Bluetooth alone, change the hours with the
phone's internet off. Afterwards set the hours back in the app (with no timer set before: clear
the timer on the website, with the schedule off).

**5. Days past midnight** (#6, in V2C's app or website, no tool): start making a timer from 22:00
to 06:00 with only Monday selected. Does the app say or draw whether it runs Monday night into
Tuesday morning, or Sunday night into Monday? Write down what it shows, and do not save it (or
clear it afterwards).

**6. Through the panel** (#1 is 0/1 and the read-back waits for the copy, as #2 showed it
must). With the key put in from the panel the charger has
started again with it; put in by hand, restart the hub (it reads the key at start). On the
charger, open "Change hours": the editor reads the hours from the charger (one cloud call);
compare with the website. Saving writes the window into the **first** timer only (the one
V2C's app writes its active preset into) and sets the charger's schedule as "Charge only during
these hours" says: with it on, the charger charges only within those hours (and any the second
timer holds) from then on. So save hours the household wants, or save with that switch off. Then
look at the website: the first timer should show the saved hours, the second as before. If the
panel says the hours were sent and not confirmed yet, open them again a minute later. To go back
to the hours the app had, activate its preset again.

**7. What to send back**: the tool's output from steps 2 to 4 (plain sentences; read it before
sending: it holds no key, ID, address or network name) and `reported-shape.json`; your notes from
steps 5 and 6. Nothing else: not the config file, not screenshots of the website or the app.

#### What the live check settled (2026-11-30)

One real Trydan (firmware 2.5.2) and V2C's real cloud, all on 2026-11-30. Only what was seen.

**The reading** (step 2), with the charger's schedule switched off (`Timer` = 0) and neither
timer set:

- **The key**: one made on v2c.cloud as [above](#the-key-from-the-panel) was accepted by
  `GET /device/reported`.
- **#4**: the cloud answered for the ID the charger reports on the home network. For this
  charger the cloud's `deviceId` is its local `ID`; one charger does not show it is always so.
- **#5, the answer's shape**: one plain JSON object, not wrapped in a list or a `data` field and
  not sent as text inside a JSON string. 94 fields, **every value a string** (hours and minutes
  too). All ten timer fields the driver reads were there (`hourstart`, `minutestart`, `hourend`,
  `minuteend`, `daysofweek`, with `_00` and `_01`). The shape (names and types, no values) is
  kept as a fixture with made-up values, `fixtures/cloud-reported.json`, and the driver reads the
  hours from an answer of exactly that shape
  (`tests::reads_the_hours_from_an_answer_shaped_like_the_real_clouds`).
- **#5, a timer not set**: hours and minutes `"0"`, days `"8"`, for both timers; the driver read
  both as not set. V2C's website showed the same two timers with no day selected and 00:00 to
  00:00, so the website and the cloud's copy agreed.
- **The daily limit**: the cloud's answer gave it as 1000 calls a day, as documented.

**V2C's app** (the watch, step 4, and a second reading):

- The household's V2C app keeps **presets** of its own, and at most one is active. With none
  active, the schedule was off and both timers were not set: the presets are not in the charger.
- **Activating a preset** switched the charger's schedule on (`Timer` = 1) and put the preset's
  hours into the **first timer** (`_00`). The second stayed not set. For a window every day the
  cloud sent days `"1234567"` and the hours as strings without leading zeros (e.g. `"10"`); the
  driver read it as that window.
- **#3, in part**: the watch saw the change in the copy at its first read, 0.1 s after the person
  pressed Enter, so it may have arrived even earlier.

**The write experiment** (step 3, case *b*), with that preset active (first timer set, second
not set). One write, then the hours put back, with the schedule switch not touched:

- **#1: the cloud numbers its timers 0/1.** `timerId` 0 moved the end of the **first** timer
  (`_00`) by one minute; the second was untouched. This is what the driver assumes.
- **#2: the copy lags.** The cloud accepted the write (HTTP 200). Its copy showed it only at the
  second read, 2.1 s later (not at 0.2 s). The put-back showed only at the third read, 4.1 s after
  it was accepted (not at 0.1 s or at 2.1 s). So one write took between 0.2 s and 2.1 s to show,
  and the next between 2.1 s and 4.1 s. A single read right after saving would have reported both
  saves as failed, although they worked: the read-back has to wait for the copy
  ([The design](#the-design)).
- Everything was as before afterwards.

**Still not known:**

- **#3**: how quickly hours set over Bluetooth alone reach the copy, if at all.
- **#4**: whether it holds for other chargers.
- **#6**: which days a window past midnight belongs to.
- **The second timer and V2C's app**:
  - whether activating a preset clears or overwrites the second timer, or leaves it alone;
  - whether deactivating one clears the first timer or only switches the schedule off;
  - whether the app shows hours written into its timer from elsewhere;
  - whether a timer can be cleared through the cloud at all (the website does it by deselecting
    its days).

  These decide whether VESTA may ever write the second timer. Until then it writes only the
  first ([`second-timer.md`](second-timer.md)); the owner runs its steps at home when he can.
- **Save from the panel**: it has not been used on a real charger.

## How it behaves

- **Reading**: `GET /RealTimeData` every `poll_interval_ms`, one request at a time, a fresh
  connection each time (no keep-alive, no proxy, no redirects, answers capped at 64 KiB).
  Parsing is tolerant: numbers may come as ints, floats or numeric strings, unknown fields are
  ignored, missing ones stay unknown (never invented), and a repeated key keeps the last value.
- **Only changes are published**, per endpoint.
- **Not responding**: three failed readings in a row mark the charger offline (one drop is
  normal on a Wi-Fi extender). It keeps trying with a backoff up to 30 s and comes back by
  itself.
- **Rediscovery**: after 60 s without answers, if the charger's ID is known, the driver asks the
  other addresses of the charger's last `/24` network and of this machine's current one (only
  `GET /RealTimeData`, 16 at a time, 1.5 s timeout, at most every 10 minutes). Only a charger
  reporting the same `ID` counts; the new address is logged.
- **Identity**: if a different charger answers at the address (another ID), its readings are
  ignored and commands are refused at once, so VESTA never controls the wrong charger.
- **Commands** send exactly one write, wait at least 1 s after the previous write (some firmware
  mixes up writes sent together), then read the charger again so the screen shows the result
  before the command is confirmed (within the Hub's 5 s). Saving and reading charging hours are
  the exceptions (cloud, then at most one local write; see [Charging hours](#charging-hours)).
- **Meter errors**: while `SlaveError` is not 0 the clamp/meter readings are not real; the
  meters are not updated (logged once). The charger's own power control deals with it.

## Status mapping

| `ChargeState` | Other fields | VESTA status |
|---|---|---|
| 0 | — | `disconnected` (no car) |
| 1 or 2 | `Paused=1`, or `DynamicPowerMode=5` (stop) | `paused` |
| 1 or 2 | `Locked=1` | `connected` (+ `locked`) |
| 2 | — | `charging` |
| 1 | `DynamicPowerMode=3` (solar only) | `waiting` for `solar` |
| 1 | dynamic control on, grid import + minimum current would exceed `ContractedPower` | `waiting` for `power` |
| 1 | `Timer=1` | `waiting` for `schedule` |
| 1 | — | `connected` |
| 3–6, anything else | — | `error` |

The three `waiting` reasons are inferences (the API has no "why"): solar-only mode stops without
surplus; the power estimate uses `MinIntensity × VoltageInstallation`; with the schedule on and a
car that is not charging, the most likely reason is being outside the charging hours (a full car
looks the same).

## API facts used

Plain HTTP on port 80, **no authentication**. Every call is a `GET`, writes included.

| Request | Answer |
|---|---|
| `GET /RealTimeData` | one JSON object with every field below |
| `GET /write/<Key>=<Value>` | `200` with body `OK` when accepted (anything else is treated as an error) |
| `GET /read/<Key>` | one value as plain text (firmware ≥ 2.4.0; not used) |

Fields read (units as reported):

| Field | Meaning | Used for |
|---|---|---|
| `ID`, `FirmwareVersion` | charger ID, firmware (some 2.4.x firmware sends `FirmwareVersion` twice) | identity, logs |
| `ChargeState` | 0 A no car, 1 B car connected, 2 C charging, 4 F system fail, 5 E pilot/ground fault, 6 D ventilation required (3 is "ventilation required" in the cloud API) | status |
| `Paused` | 0 / 1 | status, pause/resume |
| `Locked` | 0 unlocked / 1 locked (blocked for any charging) | `locked`, lock/unlock |
| `Timer` | 0 / 1: the charger's schedules are off / on | `schedule_enabled` |
| `Dynamic` | 0 / 1: dynamic power control off / on | `auto_current`, status |
| `PauseDynamic` | 0 modulating / 1 not modulating | `auto_current` |
| `DynamicPowerMode` | 0 power profiles from the app (time slots), 1 deprecated (ignored), 2 solar + minimum from the grid, 3 solar only, 4 grid + solar (as fast as the contracted power allows), 5 stop | `mode` |
| `ChargeMode` | phases: 0 single-phase, 1 three-phase, 2 mixed | how many phases to report |
| `ChargePower` | W to the car | `power_w` |
| `ChargeEnergy` | kWh this session | `session_energy_wh` |
| `ChargeTime` | s this session | `session_duration_s` |
| `Intensity` | A offered to the car (reads 0 while paused) | `current_a` |
| `MinIntensity`, `MaxIntensity` | A, limits of the offered current | `min_current_a`, `max_current_a`, clamping |
| `IntensityMeasure_L1..L3` | A measured per phase (firmware ≥ 2.5.0) | `phase_current_a` |
| `VoltageInstallation` | V | minimum-power estimate |
| `GridPower` | W from the grid (firmware ≥ 2.5.0; undocumented, sign assumed + import) | `grid` meter; older firmware: `HousePower − FVPower` |
| `HousePower` | W, the home's consumption | `house` meter |
| `FVPower` | W, solar production | `solar` meter |
| `BatteryPower` | W | `battery` meter (sign **not documented**; assumed + discharging) |
| `ContractedPower` | W, −1 when not used | `grid.limit_w` (read only) |
| `SlaveError` | 0 OK; 1–10 communication, reading, slave, waiting Wi-Fi, waiting communication, wrong IP, slave not found, wrong slave, no response, clamp not connected; more codes exist | hides meter readings |
| `ReadyState`, `LightLED`, `LogoLED`, `SSID`, `IP`, `SignalStatus`, `VoltageMeasure_*` | not used | — |

### Sources

- V2C's own API spreadsheet, tabs "HTTP GET Requests" (reviewed 2026-07) and "RS485 V2C
  Modbus", linked from V2C's GitHub (`github.com/V2Charge/Trydan_Modbus_TCP`): endpoints, write
  answer, fields, `ChargeState`, `Locked`, `Timer`, `Dynamic`, `PauseDynamic`,
  `DynamicPowerMode`, `SlaveError`, `ChargeMode`.
- V2C support pages on dynamic power control and its modes (`v2charge.com/support/power-control/`)
  and the Trydan firmware release notes (`v2charge.com/es/actualizaciones-trydan/`).
- `pytrydan` (`github.com/dgomes/pytrydan`, MIT): the `OK` answer to writes, value ranges
  (Intensity 6–32 A), the corrected order of `DynamicPowerMode` 2/3 and the deprecated mode 1,
  the corrected meaning of `PauseDynamic`, extra `SlaveError` codes.
- Home Assistant's `v2c` integration (`home-assistant/core`, `homeassistant/components/v2c/`,
  Apache-2.0): which settings are exposed and their ranges; it does not expose the contracted
  power or the power mode.
- Field reports in `evcc-io/evcc` pull requests and issues (facts only; that charger module is
  not under an open license): `Intensity` is ignored while `Dynamic=1` and `PauseDynamic=0`;
  `ChargeState` stays 2 after `Paused=1` on 2.5.0; writing `Locked=1` resets the session
  counters and on one car released the cable; `GridPower` and per-phase fields appear in 2.5.0.

Facts were read for this driver; no code was copied from any of these projects.

## What VESTA never does, and why

AGENTS.md rule 7: VESTA never takes over a safety function a device already handles. The charger
keeps the home under its contracted power by itself; VESTA must not weaken that, even by
accident. The writes the driver can send are a closed list (`api::Write`): `Paused`, `Locked`,
`Timer`, `Intensity` and `DynamicPowerMode` 2/3/4. A test sends every command, with every
combination of charger settings and thousands of currents, and checks nothing else ever leaves.
The cloud gets a closed list too (`cloud::CloudRequest`): the timer write and
`/device/reported` (the read-back after a save, and the read when someone opens the hours
editor); another test sends every command and checks the cloud never gets anything else.

| Never written | Why |
|---|---|
| `ContractedPower` | the limit the charger protects; set by the household/installer |
| `Dynamic`, `PauseDynamic` | turning off (or pausing) the charger's own power control |
| `MinIntensity`, `MaxIntensity` | installation limits (the circuit's rating); raising them could overload the wiring |
| `ChargeMode`, `VoltageInstallation` | installation settings (phases, voltage) |
| `DynamicPowerMode` 0, 1, 5 | 0 turns the app's time-slot power profiles on/off: they may hold different contracted powers per time of day. VESTA only switches between the solar modes (2, 3, 4), and only when the charger is already in one of them; otherwise it says the mode is changed on the charger itself. |
| `LightLED`, `LogoLED` | cosmetic; not part of the charger's job in VESTA's model (could become a `light` endpoint) |

Consequences the household sees:

- **Charging current**: while the charger's dynamic control is modulating (`Dynamic=1`,
  `PauseDynamic=0`, the usual setup with a clamp), the charger chooses the current itself and
  ignores `Intensity`. VESTA shows the current with "the charger sets it by itself" and refuses
  `set_current` instead of sending a write that would be ignored. When the control is off or
  paused (from the charger's app), the slider works, clamped to `MinIntensity..MaxIntensity`
  and rounded to whole amps.
- **Unlocking is sensitive**: it lets anyone charge, so it needs an authorized role and an
  explicit confirmation (`confirmed: true`); locking does not.

## Security note

The charger's local API has **no password**: anyone on the home Wi-Fi can already read it and
control it (pause, lock, change the current) with a browser. The optional `cloud_api_key` is a
real secret (see [Charging hours](#charging-hours)); it only ever goes to V2C's cloud, over
HTTPS (rustls, Mozilla's root certificates). VESTA adds no new exposure: it only
talks to the charger from the Hub on the local network, never opens the charger to the internet,
and the panel and phones reach the Hub through its own authenticated connection. The charger's
address and ID stay in the Hub's `config.json` and logs; the API never shows them. Keep the home
Wi-Fi password private (or put the charger on a separate network for devices).

## Not supported (yet)

- Showing hours changed in V2C's app before someone opens the hours editor (by design: the
  cloud is only read when someone asks).
- Phase switching (`ChargeMode`), LED brightness, the contracted power and the app's power
  profiles: see above.
- Lifetime energy counters: the local API only reports the current session.
