# Connecting an App

Status: **implemented in the Hub and the panel; only ever run with a made-up app.** The first
real app (Smart Life / Tuya Smart) is written and tested against a mocked service, but VESTA has
no registration with that service yet, so it has never signed in for real and is not offered
(it needs a registration in the Hub's environment). Security reviews of this code were still
being worked through when this note was written: it states what the code and its tests show,
nothing more (see
[Limits and open points](#limits-and-open-points)).

This document specifies how a household brings in the things it already uses with another app
("Connect an app" / "Conectar una app"): what the panel and the Hub exchange, what a driver crate
implements, what the Hub does when the person taps "Add", and what an attacker can and cannot
do. How one particular app's service is spoken to belongs to its driver crate (Tuya:
[`crates/drivers/vesta-driver-tuya/README.md`](../../crates/drivers/vesta-driver-tuya/README.md)).
How the panel proves it is the panel is in [`local-session.md`](local-session.md).

Code: `crates/vesta-core/src/account.rs` (the contract), `crates/vesta-hub/src/accounts.rs`
(routes and sign-ins), `crates/vesta-hub/src/runtime.rs` (`Runtime::add_devices`,
`JsonConfigStore`), `crates/vesta-drivers/src/lib.rs` (which apps a build has), `web/src/accounts/`
(the panel).

## Goals
1. **Seamless.** Settings → "Connect an app" → follow the steps on screen, usually scanning a
   code with the app the things came with. The things show up in the home without a restart.
2. **No developer account.** The household never registers with a vendor, creates a "project" or
   copies keys. Whatever registration a vendor demands belongs to VESTA, not to the household.
3. **No JSON.** The result is saved by the Hub. `config.json` is only where it is kept.
4. **Local after the one sign-in.** The internet is used while the person is signing in. What is
   learned becomes ordinary device entries; the account, its tokens and the app's service are not
   needed again to control the home.
5. **Brand-free above the driver.** Neither the frontend nor `vesta-hub` knows which app it is
   (AGENTS.md rule 1).

## Two layers
| Layer | Types | Who knows a brand |
|---|---|---|
| **Wire types**: what the panel and the Hub exchange | `AccountProviders`, `AccountProviderInfo`, `AccountSession`, `AccountStep`, `FoundThing`, `AccountFailure`, `AccountAnswer`, `AccountChoice` (exported to TypeScript, `web/src/api/generated/`) | Nobody. The app's name, its one-line summary, the titles and the numbered instructions are **data** the provider supplies in every UI language (`LocalizedText { en, es }`). The provider's `id` is opaque and is not a driver key. |
| **The seam**: what a driver crate implements | `AccountProvider` (`info`, `begin`) and `AccountFlow` (`step`, `answer`, `finish`), handed to the Hub as `Arc<dyn AccountProvider>` | Only the driver crate. A flow ends by handing the Hub ready `DeviceConfig` entries. Those hold device secrets and are never serialized to a client. |

The panel renders five kinds of step and has no screen written for any one app:

| `step` | The panel shows | Then |
|---|---|---|
| `ask` | A title, numbered instructions and one input (`code`, `text` or `secret`, with a label and a length limit); `error` if the last answer was refused; when the answer is optional, a second button with the provider's label (`input.skip`, "Go on without it") | The person types, the panel posts the answer; or goes on without it (`skip`) |
| `scan` | A code to scan with the app (drawn by the Hub as a QR matrix), instructions, optionally when it expires | The panel keeps asking for the session (about every 1.5 s) until the step changes |
| `working` | A title ("Looking for your things") | The panel keeps asking |
| `review` | What the app knows, each with a name, a kind (for the icon), a status (`ready`, `already_added`, `unsupported`, `not_found`) and, when the person can do something about it, a `note`: one sentence from the app (`LocalizedText`), such as why a thing cannot be added here and what to do instead | The person chooses among the `ready` ones |
| `done { added }` / `failed { reason }` | How it ended. `reason` is a closed list (`expired`, `wrong_answer`, `declined`, `offline`, `try_later`, `nothing_found`, `gone`, `save_failed`, `other`); details stay in the Hub's log | — |

Which steps come, and in which order, is up to the provider. A flow has no `done`: only the Hub
says that, once the devices are in the home.

**Asking about what was chosen.** A provider may need something more once the person has chosen,
such as an optional key for the chosen charger (`AccountFlow::more_to_ask`; the default asks
nothing). `add` then answers with that `ask` instead of `done`. Once it is answered, or skipped
when it offers that, the Hub asks the flow again and hands the choice over. Nothing is added
before that; cancelling or leaving it idle adds nothing.

## Something new
The same seam adds a device out of its box ([`new-devices.md`](new-devices.md); built so far: the contract and a made-up provider, "Demo device", in `vesta-hubd --dev`):
- **`way`** on each provider says how it adds things: `account` (absent), `on_network` (Shelly's search, V2C), `new_nearby`, and for Matter later `code` and `shared`. `new_nearby`, `code` and `shared` are started, and answered, only for the caller that started them (anyone else gets `404 gone`, as for an id that does not exist), only on the home network (`403 not_at_home` from away on every request of the session but cancelling it), and not by the panel (`403 use_a_phone`: it has no radio). One `new_nearby` at a time per home (`409 one_at_a_time`; the same caller starting again replaces its own, and one left by a phone that was removed or is no longer an admin frees the slot); it is never pushed out to make room for other sign-ins (with no room, `409 busy`), and lasts at most 20 minutes, used or not.
- **`new_step`** on the session: a step only something new has (`nearby`, `pick`, `wait`, `wifi`, `stopped`), while `step` is one today's panel already shows (`working` with the same title; `failed` when it stopped). A `pick` is answered with `POST …/answer` (the option's id), a `wait` goes on by itself or with `POST …/skip`, a `wifi` with `POST …/wifi`.
- **The Wi-Fi is the Hub's**: the password a phone typed is kept in memory only, for that phone, once the device it was typed for is in the home (a "joining" step proves nothing), for an hour after its last use on either clock (the monotonic one stops while the machine sleeps; a sweep each minute drops what ran out); never for the panel or another screen, which type it every time. It is reused only when the phone's app sends `remembered` itself after its own face or fingerprint check, with the `vesta-confirmed-by` header its own code sets and the page cannot (as for sensitive commands). A kept password that fails to join is forgotten. The Hub counts the passwords a flow takes, whatever the flow reports: one that failed, or that was followed by another before the device was saved, counts, and three end the flow (`stopped`, `wifi_failed`), since each wrong password crosses the air in the clear. Never in an answer or a log: `WifiPassword` is redacted, read straight from the request and zeroed when dropped (the request's raw bytes in the HTTP layer are not: best effort). A flow the Hub ends (too many answers or passwords, a step that failed or timed out, a crash) is told first (`cancel`), as one that is dropped.
- **`new_things`** on the session, once it is done: the ids of what it added, for their names and rooms.
- **The seam** adds `pick`, `wifi`, `attach_radio`/`radio_gone` (a radio lent by a phone, step 3), `saved` (work the Hub runs in a task of its own once the devices are saved, whatever happens to the session) and `cancel` (told before a flow that handed nothing over is dropped), all with defaults, and `AccountProvider::radio_filter`.

## The flow

```
 Panel (an admin session)                Hub (accounts.rs)                 Provider (driver crate)
 ────────────────────────                ─────────────────                 ───────────────────────
 Settings → "Connect an app"
 GET  /accounts                     ──▶  the apps on offer
 POST /accounts/{provider}/sessions ──▶  begin(the home's devices)    ──▶  a new flow
                                    ◀──  session { id, provider, step }
 ask      the person types          ──▶  POST …/{id}/answer           ──▶  flow.answer
 scan     shows the code, asks again──▶  GET  …/{id}                  ──▶  flow.step ("scanned yet?")
 working  asks again                ──▶  GET  …/{id}                  ──▶  flow.step
 review   the person chooses        ──▶  POST …/{id}/add              ──▶  flow.finish → device entries
                                         build → save → live
 done { added }                     ◀──
 "Put them on a screen" (the editor)
```

## API
All under the Hub's local endpoint, behind its session layer. Answers are JSON with
`Cache-Control: no-store`; errors are `{ "error": "<code>" }`. Bodies are limited to 16 KiB.

| Route | Body | Answer |
|---|---|---|
| `GET /api/v1/accounts` | — | `AccountProviders` (`providers: []` when there is nothing to offer) |
| `POST /api/v1/accounts/{provider}/sessions` | — | `AccountSession` with the first step · `404 unknown_provider` |
| `GET /api/v1/account-sessions/{id}` | — | `AccountSession`: asks the sign-in what to show now · `404 gone` |
| `POST /api/v1/account-sessions/{id}/answer` | `{ "value": "…" }` | `AccountSession`: the next step, or the same `ask` with `error` if refused · `404 gone` |
| `POST /api/v1/account-sessions/{id}/skip` | — | `AccountSession`: the next step, without an answer to an `ask` that offers it (`input.skip`; `AccountFlow::skip`) · `422 nothing_to_skip` · `404 gone` |
| `POST /api/v1/account-sessions/{id}/add` | `{ "things": ["…"] }` | `AccountSession`: `done { added }` or `failed { reason }`, or an `ask` about what was chosen · `404 gone` |
| `POST /api/v1/account-sessions/{id}/wifi` | `WifiAnswer` | Something new only: the home's Wi-Fi for the device ([above](#something-new)) · `403 not_at_home` (before the body is read), `not_confirmed` · `422 not_asked`, `nothing_kept`, `invalid_request` (also a password with `remembered`) |
| `DELETE /api/v1/account-sessions/{id}` | — | `204`, also for an id that names nothing |

| Refusal | When |
|---|---|
| `403 not_allowed` | The session is not an admin. Every route. |
| `404 unknown_provider` | No app with that id is on offer. |
| `404 gone` | No such sign-in: never existed, cancelled, idle too long, or pushed out by a newer one. Also the answer of an `add` whose sign-in was dropped while it ran. |
| `409 busy` | A request for this sign-in is running and another is already waiting. |
| `422 invalid_request` | The body is not the expected JSON. |
| `422 nothing_chosen` | `add` with an empty list. |
| `422 unknown_thing` | `add` with an id the last `review` did not offer as `ready`. |
| `422 nothing_to_skip` | `skip` while the step offers no way to go on without an answer. |
| `503 unavailable` | The Hub could not make a session id or run the request. |
| `403 not_at_home` | Something new (`new_nearby`, `code`, `shared`), or any request of its session, asked by a phone from away. |
| `403 use_a_phone` | Something new started by the panel itself. |
| `409 one_at_a_time` | Another caller is already adding something new. |

After any refusal the sign-in is as it was. A refused *answer* is not a refusal of the request:
it comes back as `200` with the `ask` step and its `error`.

## What "Add" does
`POST …/add`, in this order:

1. **Check the choice.** Every id must be one the last `review` offered as `ready`.
   If the sign-in asks something about it first (an optional key), the steps below wait until
   that is answered or skipped.
2. **One sign-in at a time.** A Hub-wide lock is held from here to the end, so the second of two
   sign-ins that found the same lamp finds it in the home already.
3. **Ask the flow for the entries** (`finish`, 90 s at most). If the sign-in was dropped before or
   while the app's service answered, nothing is added and the request answers `404 gone`.
4. **`Runtime::add_devices`, all or nothing:**
   1. An entry identical to one already in the home (same driver, same settings) is left out. An
      id that is taken gets the first free numeric suffix (`desk_lamp_2`, …).
   2. **Build** every driver. One that cannot be built: nothing is added (`failed: other`).
   3. **Save** through the home's `ConfigStore`, on a blocking thread. A failed save: nothing is
      added (`failed: save_failed`).
   4. **Go live**, with nothing left that can fail: the drivers and devices join the running
      home, every WebSocket session is told to resync and sends its client a **full snapshot**
      (the same path as after falling behind), and only then do the new devices' loops start, so
      no screen sees an update for a device it has no snapshot of.
5. **Answer `done { added }`** with the number really added (it can be less than chosen, even 0,
   when the home already had them). An empty hand-over from the flow is `failed: nothing_found`.
6. **The sign-in is over either way**: the flow, and whatever it learned from the app's service,
   is dropped. How it ended stays readable until the session itself goes.

The request runs in a task of its own, so a panel that goes away mid-request never leaves
devices saved but not live.

**Where it is saved.** `JsonConfigStore` appends the entries to the `devices` list of the
`config.json` the home was loaded from (`vesta-hubd --config`; in the app, `config.json` in its
data folder) and replaces the file atomically: a temporary file in the same directory, flushed,
then renamed, so a crash leaves the old or the new file. Everything else in the file is kept,
including settings this build does not know. On unix the file ends up readable by its owner only
(`0600`), whatever it allowed before, and the temporary file is created that way and created new,
so the keys are never readable by others on the way. Other platforms get no such restriction
from this code.

**Where it is not saved.** A Hub without a config file (`vesta-hubd --dev`) keeps added devices
in memory. (A new home, `vesta-hubd --home` or the app, has a config store before it has a file:
the first save creates `config.json`, see [`first-run.md`](first-run.md).) Real apps are **not offered** there: "done" must never
be followed by devices that are gone after a restart. Only made-up apps are.

**What it does not do.** The things are added to the home, not to a screen. The last step points
the household to the editor ("Put them on a screen": **Edit**, then **Add**).

## Sign-ins (sessions)
- A sign-in lives in the Hub's memory only. A restart forgets every one of them.
- Its id is 32 bytes from the OS random source (base64url), compared in constant time. No route
  lists sign-ins.
- **At most 4 at once**; starting another drops the oldest.
- **Idle for 15 minutes** (no request) and it is dropped, by a timer, not only when someone next
  uses the API.
- **One request at a time** per sign-in, and one more may wait; further ones get `409 busy`.
- **5 refused answers** end it (`failed`), also those to a question about the choice (nothing
  is added then). An answer longer than 512 characters is refused without asking the provider
  (a key made on a vendor's website can be long).
- **A provider that does not answer** counts as "the app's service could not be reached"
  (`offline`): 20 s for a step, 30 s for an answer, 90 s for the hand-over.
- A sign-in that failed or finished keeps no flow. Dropping a sign-in (cancel, idle, pushed out)
  drops the flow at once, and an `add` still running for it adds nothing.

## Never serialized, never logged
- **Device entries** (`DeviceConfig`) from a flow go to the runtime and the store only. No
  response carries them; the API shows the new devices as it shows any device (capabilities,
  never driver names or driver config). Why an addition failed is logged Hub-side and reaches
  the panel only as `save_failed` or `other`.
- **What the person typed.** `AccountAnswer` prints as `<redacted>` and the Hub's internal
  request type has no `Debug` at all.
- **The code to scan.** Whoever scans it signs in, so it leaves the Hub only as the QR matrix of
  the current step; `FlowStep` prints without it, and it is not logged even when it does not fit
  in a QR code.
- **The home's existing device entries** are passed to a provider (`begin`), so it can mark what
  is already there. They hold device secrets; the Hub itself puts them in no response and no
  log. A provider only ever receives the entries of its own driver: the composition root
  (`vesta-drivers`, `own_devices_only`) filters the list before the driver crate sees it.
- **Account tokens** are a provider's business and must die with its flow (the `AccountFlow`
  contract). For Tuya see its README: nothing of the account is stored.

## Which apps a build offers
- A driver crate implements `AccountProvider`. `vesta-drivers` (the composition root) lists them
  in `account_providers()`, one per driver feature that has one, and the embedder passes that
  list to `Hub::with_accounts`. `vesta-hubd` and the app both do.
- `demo_account_providers()` (feature `sim`) is the made-up **"Demo app"** with simulated
  devices and no secrets, passed to `Hub::with_demo_accounts`: by `vesta-hubd` only with `--dev`
  or `--demo-app` (to try the first run's things step; what it adds is saved in that home), never
  by the app (its sample home is the panel's own, [`first-run.md`](first-run.md)).
- **Shelly needs nothing.** `account_providers()` includes it whenever the `shelly` feature is
  on. There is no sign-in: it finds the devices on the home network (multicast DNS), asks for a
  device's password only when one is set, and lists what it found
  ([`crates/drivers/vesta-driver-shelly/README.md`](../../crates/drivers/vesta-driver-shelly/README.md)).
- **V2C needs nothing either.** `account_providers()` includes it whenever the `v2c` feature is
  on. The charger does not announce itself, so the provider asks the home network for it:
  - who: the chargers already in the home, then the hub's own private `/24`;
  - what: `GET /RealTimeData` once each, 16 at a time, within 45 s;
  - result: what it found, as new entries with the charger's address and ID.

  Once chargers are chosen it asks, optionally, for the key from V2C's website (so the charging
  hours can be changed from the panel). The key is checked with V2C's cloud before anything is
  added, and the person can go on without it.

  Something on the home network that answers like a charger is listed like one, under the
  provider's own name ("Car charger"), never one it chooses. Details in
  [`crates/drivers/vesta-driver-v2c/README.md`](../../crates/drivers/vesta-driver-v2c/README.md),
  "Adding it from the panel".
- **Tuya needs a registration.** Its service identifies the calling project by a client ID and a
  "schema" that Tuya issues per integrator. VESTA must use its own, never another project's, and
  has none yet, so the repository holds none. `account_providers()` includes the Tuya app only
  when the Hub's environment has both `VESTA_TUYA_CLIENT_ID` and `VESTA_TUYA_SCHEMA`, or else
  when they were set while it was compiled (`tuya_registration()`: the Android app has no
  environment, so a distributor builds it in; it is then readable in the APK, which the README
  explains is acceptable for an identifier that is not a secret). A registration belongs to
  whoever builds and distributes VESTA, not to a household, which is why it is not in
  `config.json`.

## Threat model
| Who | Can | Cannot |
|---|---|---|
| Someone who can touch the panel (visitor, babysitter) | Everything these routes offer: the panel's session is an admin and connecting an app asks for nothing else (no settings PIN). So: sign in with an account of their own and add its things to the home. | Read device secrets back: no response carries them. |
| A session that is not an admin (member, guest) | Nothing here | Reach any of these routes (`403 not_allowed`). |
| Another admin session (a second screen) | Start sign-ins of its own. Push out someone else's sign-in by starting a fifth (the oldest goes; it adds nothing). | Read, answer or finish a sign-in whose id it does not have. Make two sign-ins add the same device twice. |
| The app's service (or whoever answers in its place) | Decide what the account contains: names, kinds, and the settings the provider turns into device entries. Know that this home signed in, when, and from which address. Stall: each call into the provider is cut off after 20, 30 or 90 s. | Be needed afterwards. Add anything the person did not choose from the list. Keep a sign-in alive in the Hub past its limits. What a provider sends to its service is that provider's list of requests, not something the Hub core adds to (Tuya: a closed list in its README). |
| A hostile account (the person is talked into signing in to one that is not theirs) | Show its own names in the list. Offer devices that will not work. | Add a thing that was not shown as `ready` and chosen. Replace a device the home already has: an identical entry is skipped and a taken id gets a new one. What an account can make a provider do beyond that is bounded by the provider (Tuya, per its README: names are cleaned and cut to 64 characters, at most 16 homes and 256 devices are read, and a device that is not heard on the home network shows as "not found"). |

Out of scope here: another program on the device (covered by `local-session.md`), a compromised
hub OS, and a driver crate that misbehaves (providers are compiled in and trusted like drivers).

## What is tested
Tests are in `crates/vesta-hub/tests/accounts.rs` unless marked *unit* (the test module of
`crates/vesta-hub/src/accounts.rs`).

| Property | Test |
|---|---|
| A whole sign-in ends with the new devices in the home | `a_sign_in_ends_with_new_devices_in_the_home` |
| Admins only, on every route | `only_admins_get_in` (*unit*) |
| A refused answer can be corrected; too many end the sign-in | `a_wrong_answer_can_be_corrected`, `too_many_refused_answers_end_the_sign_in` |
| A choice can wait for an optional answer: answered, skipped, refused, or cancelled (nothing added) | `a_choice_can_wait_for_an_optional_answer`, `skipping_needs_a_question_that_offers_it`, `a_sign_in_dropped_while_asking_about_the_choice_adds_nothing` |
| The cap on sign-ins, idle expiry by timer, cancel | `keeps_few_sessions_and_drops_idle_ones` (*unit*), `an_idle_sign_in_is_gone`, `cancelling_drops_the_sign_in` |
| Ids that were not offered change nothing | `unknown_ids_change_nothing` |
| A failed save or an unwritable file adds nothing | `a_failed_save_adds_nothing`, `a_config_file_that_cannot_be_written_adds_nothing` |
| New devices land in the config file; the file becomes `0600` | `new_devices_are_saved_to_the_config_file`; unit tests of `JsonConfigStore` in `runtime.rs` |
| Two sign-ins add the same device once | `two_sign_ins_add_the_same_device_once` |
| Real apps only where devices are saved | `real_apps_are_offered_only_where_devices_are_saved` |
| A sign-in cancelled during `add` adds nothing; one request waits, the next is `busy` | `cancelling_during_an_add_adds_nothing`, `only_one_request_waits_for_a_busy_sign_in` |
| The Tuya app is offered only with a registration | `crates/vesta-drivers/src/lib.rs`: `the_tuya_apps_are_offered_only_with_a_registration` |

All of these use the made-up app or a test provider. The Tuya provider's own tests run against a
mock on loopback (its README).

## Limits and open points
- **Never run against a real service.** There is no registration, so the Tuya sign-in has only
  met a mock built from this project's reading of Tuya's open-source SDK. What a first real
  sign-in has to confirm is listed in the Tuya README (whether the requests and signature are
  accepted, what the service answers before the code is scanned, how long a code lasts, …).
  Until then: `tinytuya wizard` + `vesta-hubd tuya-import`.
- **Reviews are not closed.** Two review rounds of this backend found security issues, and fixes
  were still landing when this note was written. Treat the tables above as a description of the
  code at that moment, backed by the tests named; re-read `accounts.rs` before relying on a
  property that has no test.
- **No settings PIN.** "Add a phone" asks for the PIN before adding someone who lives here;
  "Connect an app" asks for nothing beyond the panel's own session. Anyone at the panel can add
  devices from an account of theirs.
- **Nothing announces an addition.** Other screens receive the new snapshot; no message tells
  the admins that devices were added, or by which sign-in.
- **Taking a thing out again** is "Things in your home" in the settings (`DELETE
  /api/v1/devices/{id}`, see "What the household can change" in
  [`capabilities.md`](capabilities.md)). A removed thing can be brought in again by a later
  sign-in.
- **Placing is one tap away, not automatic.** Added things are in the home but on no screen;
  the last step offers "Put them on a screen", which opens the editor with its "Add" list.
- **A provider that bypasses the composition root sees the whole home.** The filter that limits
  a sign-in to its own driver's entries lives in `vesta-drivers`; a provider handed to
  `Hub::with_accounts` directly (as tests do) receives every entry.
- **Owner-only permissions are unix-only.** On other platforms the saved config gets whatever
  the platform gives a new file.
- **The registration is read from the Hub process's environment and nowhere else.** There is no
  packaged way to supply one yet (for example to the Android app).
- **Names are the provider's to clean.** The Hub shows a found thing's name as the provider
  gives it; nothing in the Hub core limits its length or characters.
- **Two languages.** `LocalizedText` is `en` and `es` and nothing else.
