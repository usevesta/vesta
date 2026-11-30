# A thing's settings from the screen

Status: **implemented in the Hub and the panel; tested with test drivers, the simulator's car
charger and a pretend V2C charger and cloud.** The first real use is a V2C charger: whether the
home has solar panels and a battery, and the key for its charging hours
([`crates/drivers/vesta-driver-v2c/README.md`](../../crates/drivers/vesta-driver-v2c/README.md),
"The key from the panel").

Some of what a driver needs to know only the household can tell it: whether the home has solar
panels, or a key from a vendor's website. Until now that meant editing `config.json`, which
nobody does (AGENTS.md rule 5). This is how a driver lets the household set a few of its
settings from the screen, without the Hub or the panel knowing which brand it is (rule 1).

Code: `crates/vesta-core/src/settings.rs` (the contract), `crates/vesta-drivers/src/lib.rs`
(`Registry::register_settings`), `crates/vesta-hub/src/devices.rs` (routes),
`crates/vesta-hub/src/runtime.rs` (`Runtime::change_settings`,
`ConfigStore::set_device_config`), `web/src/things/ThingSettings.tsx` (the panel).

## Two layers

| Layer | Types | Who knows a brand |
|---|---|---|
| **Wire types**: what the panel and the Hub exchange | `DeviceSettings`, `DeviceSetting`, `SettingValue`, `SettingsChange`, `SettingChange`, `NewSetting` (exported to TypeScript) | Nobody. A setting has an opaque `key`, a label and instructions the driver supplies in every UI language (`LocalizedText`), and a value: a **switch** (`on`) or a **secret** (`set`, `max_chars`: never its value). |
| **The seam**: what a driver crate implements | `HouseholdSettings` (`settings`, `apply`, `check`), registered per driver key in `vesta-drivers` | Only the driver crate. It reads and writes the device's driver config, which holds device secrets and never reaches a client. |

A driver declares as few settings as it can: those only the household can know. What the
device reports by itself never becomes a setting, and neither does anything that weakens a
safety function (rule 7): a charger's contracted power is never one.

## API

Under the Hub's local endpoint, admins only (`403 not_allowed`), `Cache-Control: no-store`.

| Route | Body | Answer |
|---|---|---|
| `GET /api/v1/devices/{id}/settings` | — | `DeviceSettings` (empty when the driver declares none) · `404 unknown_device` |
| `PUT /api/v1/devices/{id}/settings` | `SettingsChange`: `pin`, `changes` | `DeviceSettings` as they are now |

| Refusal of a change | When |
|---|---|
| `404 unknown_device` | No such device. Said before the PIN is checked. |
| the settings PIN's (`403 pin_not_set`, `pin_required`, `pin_wrong`, `pin_unknown`, `422 pin_invalid`, `429 pin_locked` with `Retry-After`) | As for adding someone who lives here ([`pairing.md`](pairing.md)): the same PIN, the same count of wrong tries. |
| `422 unknown_setting` | The driver declares no such setting for this device. |
| `422 invalid_setting` | Not a value it takes (the wrong kind, empty, too long), or a config the driver cannot run with. |
| `422 not_accepted` | The vendor's service refused it (a key that is wrong, or not for this device). |
| `503 not_checked` | It could not be checked: no internet, or the service or the device did not answer. |
| `429 try_later` | The service takes no more requests for now (a daily limit). |
| `422 invalid_request` · `400 invalid_json` · `415 json_required` | Not the expected body. |
| `500 save_failed` | It could not be saved. |

Every refusal is a code and nothing else. **After any refusal nothing has changed.**

## What a change does

`PUT …/settings`, in order, in a task of its own (a panel that goes away mid-request never
leaves a change half done):

1. **The device** must be in the home, its driver running.
2. **The settings PIN**, every time.
3. **One change at a time** in the whole home (the lock that adding and renaming take).
4. **The driver applies it** (`apply`): the new driver config, checked by the driver's own rules,
   the same as when the Hub starts. Nothing changed: the answer is the settings as they are,
   and nothing is saved.
5. **The driver checks it** (`check`, 15 s at most): for a key, one request to the vendor's
   service. It may complete the config: for example, the device's own ID learned on the way.
6. **The driver is built** with it. A config it cannot run with is never saved.
7. **Saved** through the home's `ConfigStore` (`set_device_config`): `JsonConfigStore` replaces
   the device's `config` in its entry. Every other byte of the file stays as it was, and the file
   stays `0600`.
8. **Live**, with nothing left that can fail:
   - the device's loop stops and the new driver takes its place;
   - the device's description is rebuilt with the household's names and room;
   - every WebSocket session resyncs (a full snapshot);
   - the new loop starts.

   A meter more or less, or hours that become editable, reach every screen this way. Whether it
   answers is kept; its readings come with the first one of the new loop. Its durable state
   (`--state-dir`) is the same as before.

## The panel

Settings → "Things in your home" → a thing. Under its name and room, **Settings**, when the
driver declares any:

- **A switch**: its label, the driver's line of help, and **Yes / No**.
- **A secret**: its label and whether it is **Added**. With **Add** (or **Change** and
  **Remove**). Add and Change show the driver's numbered instructions and a hidden input that
  can be shown while typing. The panel's words go under any driver's label, so in Spanish they
  need no gender: «Se ha añadido» / «Sin añadir», never «Añadido» under «Clave…».
- **Every change asks for the settings PIN** on the usual pad. A home without one chooses it there
  first: the pad starts by choosing, as the first run does. A PIN this home cannot check says so
  and changes nothing.
- **Refusals in plain words.** A key that was not accepted goes back to typing it. The panel's
  words are listed in `web/src/i18n/locales/*.ts` (`things.settings`); the driver's words come
  with the settings.

## Never shown, never kept

- **A secret's value** is in no answer and no WebSocket message (only `set`), in no log (requests
  print as `<redacted>`, refusals are codes, the Hub logs that settings changed and nothing
  else), and in no error. A driver's state never holds it either: state is the driver's own,
  and a test reads it. The only place it is written is the device's entry in `config.json`, like
  any device secret.
- **The panel** sends what was typed once, with the PIN, and keeps neither: not in its stores, not
  in the browser's local or session storage. The input asks the browser not to fill or remember
  it (`autocomplete="off"`).

## Threat model

| Who | Can | Cannot |
|---|---|---|
| Someone at the panel without the PIN | See which settings a thing has and whether a secret is set. | Change any of them. Read a secret. |
| An admin with the PIN | Switch, put in, replace and take out what the driver declares. | Set anything the driver does not declare. Read a secret back. |
| A member or guest | Nothing here (`403`). | — |
| The vendor's service | Answer a check: take a key or refuse it. | Be asked anything outside the driver's closed list of requests (V2C: one `GET /device/reported`). |

Guessing the PIN through this route counts against the same limit as anywhere else.

## What is tested

| Property | Test |
|---|---|
| Put in, replaced, a switch, taken out; the PIN (none yet, none sent, wrong); saved in place, `0600`; the new description on every screen; nothing changes when nothing changes | `crates/vesta-hub/tests/device_settings.rs`: `a_key_is_put_in_replaced_and_taken_out` |
| Every refusal is a code and changes nothing, the device never restarted | `refusals_change_nothing` |
| A failed save changes nothing | `a_failed_save_changes_nothing` |
| The secret and the PIN in no answer, WebSocket message, log line or device state | the three above (`check_nothing_leaked`), and `crates/vesta-drivers/tests/v2c_key.rs` for V2C |
| The panel keeps nothing in browser storage | `web/src/things/secrets-never-kept.test.ts` |
| The panel, end to end, against `vesta-hubd --dev` (the simulated charger's solar panels) | `web/e2e/thing-settings.e2e.ts` |

To look at the screens with a secret, run `crates/vesta-drivers/examples/v2c_panel.rs`. It is a hub
with a pretend V2C charger and cloud on loopback, and it takes `demo-key-1234`, refuses other keys
and acts as "no internet" for `no-internet`.

## Limits

- **Restarting a device to apply a change** stops what it was doing. Its loop starts again at
  once, and a command that was running when the change landed may fail (the panel says so as it
  does for any failed command).
- **In memory** (`vesta-hubd --dev`), a device's state starts again empty after a change.
- **Two kinds** (switch, secret). Others (a number, a choice) can be added the same way, when a
  driver needs one.
- **Nothing announces a change** to the other admins, as with renaming.
