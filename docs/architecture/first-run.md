# First run

Status: **implemented in the Hub, `vesta-hubd --home`, the app and the panel; checked in a
browser against `vesta-hubd --home` with the made-up app.** Not yet run on the wall tablet.

How a new installation becomes a household's home without a file or a command: the Hub starts as
a real, empty home that says it is not set up, and the panel walks whoever installs it through
naming it, choosing the settings PIN, bringing things in and making the first screen. Code:
`crates/vesta-core/src/home.rs` (the model), `crates/vesta-hub/src/{home,folder}.rs` (route and
folder), `apps/hubd/src/main.rs` (`--home`), `apps/tauri/src-tauri/src/hub.rs` (the app),
`web/src/setup/` (the panel), `web/src/app/sample-home.ts` (the sample home).

## What a home is on disk

One folder ([`HomeFolder`](../../crates/vesta-hub/src/folder.rs)): `vesta-hubd --home DIR`, or
the app's data folder (`~/Library/Application Support/com.usevesta.app/` on macOS,
`/data/user/0/com.usevesta.app/` on Android).

The folder holds three kinds of file. Only the first kind is **the home**.

**The home: what the household made** (`HomeFolder::HOME_FILES`). None of these exists until
something of it is saved, and only `config.json` decides whether there is a home and whether it
is set up.

| File | Holds | Written |
|---|---|---|
| `config.json` | The home's name, whether it is set up, its things and rooms. Device keys | When something of it is first saved; owner-only (`0600` on unix) from its first byte |
| `dashboard.json` | The screen | When it is first saved |
| `scenes.json` | The household's scenes ([`scenes.md`](scenes.md)) | When the first scene is saved. A new home has none, and the first run writes none. A broken one does not stop the Hub or hold up the first run: the home runs without scenes and the file is left alone |
| `state/` | What devices remember across restarts (never secrets) | By the devices |

**Who may change it: chosen by the household, kept by the Hub.** These are written during the
first run, before the home is set up, so they say nothing about whether it is.

| File | Holds | Written |
|---|---|---|
| `settings-pin.json` | The settings PIN, hashed (see [`pairing.md`](pairing.md)) | When one is chosen; owner-only |
| `clients.json` | The phones of the home (`vesta-hubd --home` only: the app has no link yet) | When a phone is added |

**The Hub's own bookkeeping.** These may appear as soon as the Hub starts, before anything of the
home exists, and never count as a home.

| File | Holds | Written |
|---|---|---|
| `identity.key`, `clients.lock` | The Hub's key for the link to phones, and the lock that keeps two Hubs off one folder (`vesta-hubd --home`) | When the Hub starts |
| `link.json`, `lookup.key` | Where the link listens, so phones find the home after a restart, and how phones look the home up (written by the link once the phone's proxy and home lookup are in) | When the link starts |
| `panel-port` | The port the app's panel used last (the app only) | When the app starts |
| `DEVELOPMENT-ONLY` | Left by `vesta-hubd --dev --data-dir`: `--home` refuses such a folder outright | By `--dev` |

So a folder holding only the Hub's files, or a settings PIN (for example an app data folder left
by an earlier version, where a PIN was chosen while the app showed the simulated home), is still a
new home; a `config.json` without `setup` next to any of them is still a home that is set up. The
tests that look at the folder look at the home's files only (`crates/vesta-hub/tests/first_run.rs`,
`web/e2e/first-run.e2e.ts`).

`vesta-hubd --home` creates the folder readable by its owner only (`0700`), refuses one marked
`DEVELOPMENT-ONLY` by `--dev`, and keeps everything else as `--config`/`--dashboard`/`--data-dir`
would. Those flags still work as before; `--home` is the simple way and conflicts with them.

## What "not set up" means

Two members of `config.json` (`schema_version` stays 1):

- `home_name`: always there. Empty means "not named yet".
- `setup`: optional, added within schema version 1. `"pending"` while the first run is not over;
  absent once it is. **A config without it is a home that is set up**: every `config.json`
  written before the first run existed (hand-written, `tuya-import`, the app's) comes up as it
  was, set up and untouched. Starting the Hub never writes to it.

A folder with no `config.json` is a new home: no name, no things, `setup` pending, an empty
screen (`Dashboard::new_home`: no pages, the default look). Nothing is written until something is
saved; the first save writes the whole new `config.json`. A missing `dashboard.json` next to a
`config.json` is an empty screen (a first run left after naming the home). A file that is there
but cannot be read or is not valid stops the Hub with an error, as before: it is never replaced.

Finishing the first run removes `setup`. It cannot be set back from the panel.

## The route

| Route | Who | Answer |
|---|---|---|
| `GET /api/v1/home` | anyone of the home (listed in `access.rs`) | `HomeInfo { name?, set_up }` |
| `PATCH /api/v1/home` | admins | `HomeUpdate { name?, set_up? }` → `HomeInfo` · `403 pin_not_set` · `422 invalid_name`, `invalid_update` · `500 save_failed` |

- Names follow the rule of every name the household types (`vesta_core::text`): trimmed, at most
  40 characters, no characters nobody can see; refused, not cleaned.
- **Finishing (`set_up: true`) needs a settings PIN, on every hub.** A home handed over without
  one lets anyone at the panel later choose the first PIN and add themselves as someone who lives
  here. `403 pin_not_set` changes nothing, not even a name sent with it. A PIN that is set but
  cannot be checked (`pin_unknown`) counts as chosen: the panel fails closed there anyway.
- Saved first (`ConfigStore::set_home`, the rest of the file's text kept), then live; every
  WebSocket session then gets a fresh snapshot, and the panel asks `GET /home` again on every
  snapshot, so a second screen notices when the first run ends elsewhere.
- **Phones hear the name the home has now.** The Hub tells the link the home's name when it
  starts and whenever it changes (`PhoneLink::set_home_name`), so a phone that joins after the
  first run is told the chosen name ("Casa is ready"), not the one the link was started with
  ("Home" for a new home). A phone added earlier asks `GET /home` each time it connects to the
  home and keeps the answer in its list of homes; a name given to the home on that phone still
  wins there.
- `vesta-hubd --dev` runs the simulated home, which is set up: the development loop never meets
  the first run and stays one command. To try the first run: `vesta-hubd --home <empty folder>`
  (add `--demo-app` for "Connect an app"), or `?demo=1&first_run=1` with no hub at all.

## The flow on the panel

Shown instead of the everyday screen while `set_up` is false (`web/src/setup/`). Wall-first:
large type, controls at least 56 px tall, English and Spanish.

| Step | What | Skippable |
|---|---|---|
| Welcome | Language (two large buttons); "Start"; "Look around with a sample home first" | — |
| Name | "What do you call this home?", prefilled with "Our home" / "Nuestra casa" | No, but the suggestion is one tap |
| Settings PIN | The existing pad, choose and repeat, with one sentence on what it protects. A home that already has one says so and goes on | **No** |
| Things | One button per app the home offers ("Connect an app", the same sign-in as in the settings, ending back here; with the Shelly driver, "Shelly", which looks for devices on the home network). With none: "You can add your things later from the settings." | Yes ("Later") |
| First screen | "Make my screen for me" or "I'll arrange it myself" (finishes and opens arranging). A screen saved already: "Keep my screen" or "Make it again for me" | — |
| Done | The everyday screen, with one line: where the settings are | — |

**Make my screen for me** (`web/src/setup/make-screen.ts`, pure, tested) builds tiles for things
only, never scene buttons (a new home has no scenes), with the editor's own
rules: the tile a thing gets is `widgetForItem`'s, rooms group as `groupByRoom` does. One room or
none: one "Home" page. Several: a page per room, named after it, with an icon guessed from its
name in either language, and "Other things" for things in no room. The clock goes first on the
first page; with no things at all the screen is just the clock. Never more pages or tiles than
the Hub accepts. The look, screensaver and doorbell settings are kept.

**Coming back.** The step this screen is on is remembered (per screen, like its language). After
leaving half way, a reload or a restart, the first run picks up there, but never past what is not
done: no further than the name before the home has one, no further than the PIN before there is
one (`resumeStep`). Without a remembered step it starts at the first step not done.

## The sample home

A fresh installation is no longer the simulated home. The first run offers the sample home as a
choice; it is the panel's own sample (`web/src/demo/`, the same as `?demo=1`), held in the
screen's memory, with a banner "This is a sample home. Nothing you do here is kept." and **Set up
my home** to go back.

- **Nothing reaches the real home.** While the sample is shown, none of the real home's views are
  mounted and its connection is closed; the sample's things, phones, settings PIN and screen are
  made up and live in memory. Going back clears what the sample left in shared screen state (an
  edit of its screen, even one being saved). A restart always comes back to the real home's
  first run.
- **No Hub restart.** Because the sample is the panel's, switching does not restart the in-process
  Hub (`apps/tauri/src-tauri/src/hub.rs` only decides which home to run, the real one, always).
- The sample home keeps its sample scene ("Good night"); the first run in demo mode
  (`?demo=1&first_run=1`) starts like a new home, with an empty screen and no scenes.
- The app no longer offers the made-up app ("Demo app"): a real home would keep what it adds.
  `vesta-hubd` offers it with `--dev`, or with `--demo-app` to try the things step of a real
  first run.

## Who may do what

| | Admin (the panel, an admin phone) | Member | Guest |
|---|---|---|---|
| See the home's name and whether it is set up | yes | yes | yes |
| Name the home, finish the first run | yes (finishing needs a PIN) | `403 not_allowed` | `403 not_allowed` |

In `access.rs` terms: `GET /api/v1/home` is in the `Home` list next to the devices, the dashboard
and the scenes; `PATCH` is a setting, not the "household" level (admins and members) that
activating a scene uses.

Someone at the panel during the first run can do everything the steps offer: the panel's session
is an admin, and nobody has chosen a PIN yet. That is what the PIN step closes.

## What is tested

| Property | Test |
|---|---|
| An empty folder set up through the API, started again as the same home (name, things, screen, PIN) | `crates/vesta-hub/tests/first_run.rs` |
| A new home has no scenes and the first run writes none; a scene saved later is in the folder after a restart; a broken `scenes.json` does not hold up the first run | same |
| The Hub's own files (key, phones, lock, `link.json`, `lookup.key`, port) and a settings PIN never make a new home look set up, nor a set-up home look new | same; the app's and `vesta-hubd`'s unit tests (a `--home` folder started twice) |
| A restart half way; an existing home comes up set up with its files byte for byte; a broken file is not replaced | same |
| Refusals; finishing without a PIN changes nothing, also with sign-in off | same |
| Everyone reads `GET /home`, only admins `PATCH` it, through a phone's tunnel; it is not the "household" level scenes are activated with | `tests/phone_api.rs`, unit tests in `access.rs` |
| `config.json` created by its first save, owner-only; `set_home` keeps the rest of the text | unit tests in `runtime.rs` |
| A phone that joins after the home was named (or renamed) is told its name; one added before learns it when it next connects, and its own name for the home still wins | `crates/vesta-hub/tests/phone_proxy.rs` (the real link, the Hub and the phone's proxy); `crates/vesta-link/tests/pairing.rs`; unit test in `vesta-link`'s `homes.rs` |
| `vesta-hubd --home`: flags, a new folder is a real empty home, owner-only | unit tests in `apps/hubd/src/main.rs` |
| The app: an empty data folder is a real, empty home; a home from before stays set up | unit test in `apps/tauri/src-tauri/src/hub.rs` |
| Steps, resuming, "make my screen for me" (things only, no scene buttons), the store, the live API, leaving the sample home, what the sample home starts with | `web/src/setup/*.test.ts`, `web/src/live/setup.test.ts`, `web/src/app/sample-home.test.ts`, `web/src/demo/demo-start.test.ts` |
| The whole first run against `vesta-hubd --home` on an empty folder, then a restart | `web/e2e/first-run.e2e.ts` |

## Honest limits

- **A phone hears a new name when it next connects**, not while it stays connected: renaming
  the home does not reach a phone's list of homes until the app connects again (it starts, or
  the phone changes networks). What the app shows inside the home comes from `GET /home` and is
  current. (The app has no link yet.)
- **Not checked in the app.** The flow was walked in a desktop browser against `vesta-hubd
  --home` (and in demo mode); the app's change (`hub.rs`) was checked by its unit test and a
  desktop compile, not by running the app or on Android (running it would use the app's real
  data folder on this machine).
- **The first `config.json` of a new home is rewritten as a whole** when its first thing is added
  (an empty `devices` list is not spliced), so its keys come out in alphabetical order. Valid and
  never edited by hand, but not the order the Hub wrote it in.
- **Renaming the home later** has a route but no screen in the settings yet.
- **"Make my screen for me" does not set up the doorbell** (wake on ring, the doorbell overlay);
  only pages and tiles.
- **The things step offers what the home offers.** A build with the Shelly driver (`vesta-hubd`,
  the app) offers finding Shelly devices on the home network, which needs no registration; its
  button reads "Shelly" with the provider's one line, under "Lights, plugs, blinds and more, from
  the app they came with", which does not fit a search of the home network. Apps that need a
  registration are offered once VESTA has one ([`accounts.md`](accounts.md)); `tuya-import`
  remains the way in for Tuya until then. With nothing to offer, it says things can be added
  later.
- **Two languages.** English and Spanish.
