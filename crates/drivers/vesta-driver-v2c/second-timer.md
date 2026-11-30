# The second timer

Status: **built (2026-11-30): a save writes one window into the first timer only**, and a second
timer set elsewhere is read and shown, never written. The steps at the end are how to learn
whether the second could ever be written safely. The owner runs them at home when he can; they do
not block anything.

The goal: **VESTA never leaves hours in the charger that the household's own app does not show.**

## What is known (2026-11-30, one Trydan, firmware 2.5.2)

From the live check (README, "What the live check settled"):

1. The charger has two timers. The cloud numbers them 0/1: `timerId` 0 is the first (`_00`).
2. The household's V2C app keeps **presets** of its own, with at most one active. The presets are
   not in the charger: with none active, the schedule was off and both timers were not set.
3. **Activating a preset** switched the schedule on (`Timer` = 1) and put the preset's hours into
   the **first timer**. The second stayed not set.
4. The cloud's copy shows a write after 2 to 4 s (the read-back fix waits for it).
5. A timer can be cleared on V2C's website (deselect its days). No documented cloud request
   clears one.
6. The hours cannot be set over the charger's local API. V2C's own app sets them over Bluetooth,
   or through the cloud when away. A hub on the home network has no Bluetooth to the charger, so
   VESTA uses the cloud (the owner's decision).

**Why the app shows two timers and lets only one be active.** They are presets kept by the app,
not the charger's two timers: activating one writes it into the charger's first timer and
switches the schedule on, so only one can be active at a time (points 2 and 3). Not yet seen:
whether deactivating clears the first timer or only switches the schedule off (step 2 below).

## The problem (as the save was before)

A save used to write the window into **both** timers, so that a second window saved earlier never
stayed behind (no request is known to clear a timer). Under 0/1 numbering, that filled the second
timer:

- **The app does not show it.** The app shows its presets, and its presets only use the first
  timer.
- **It outlives the household's actions.** When the app later activates a preset, it rewrites the
  first timer (point 3). If it leaves the second alone, the charger follows the preset **and**
  VESTA's old hours, and nothing in the app says why.

The panel would show the leftover, since it reads both timers, but only when someone opens the
hours there. A household that uses the app would not.

## What a save does

**One window, into the first timer only.** Code: `save_schedule` and `write_first_timer` in
`src/lib.rs`; tests in `src/tests.rs`
(`only_the_first_timer_is_written_and_a_second_set_elsewhere_is_shown`, `the_cloud_only_ever_gets_timers`).

- **The capability says `max_windows: 1`.** Writing two windows needs the second timer.
- **The first timer only.** VESTA writes the same timer the household's app writes, so whatever
  the app does next (activate a preset, deactivate one) acts on VESTA's hours as on its own. VESTA
  never adds a second, unseen window.
- **A second timer set elsewhere** (on the website, over Bluetooth, by an older VESTA) is read
  and shown, never written (`state.charging_schedule.set_elsewhere`, brand-free). Under the hours,
  the panel says: "The charger also follows these hours. They were set outside this screen and can
  only be changed there." The same hours in both timers show once.
- **The read-back** waits only for the first timer to show the new hours; the second may hold
  anything.
- **The schedule switch** stays as it is: on or off, locally.

**What this gives up.** Two windows from the panel, and overwriting a foreign second timer with
the saved hours. Both come back only if the steps below show they are safe:

| If the steps show that… | Then the save may… |
|---|---|
| the app **clears** the second timer when it activates a preset **and** when it deactivates one | write the second timer too: the app's next action removes anything VESTA put there |
| a timer **can be cleared** through the cloud (writing days `"8"`, below) | write the first timer and **clear** the second: the charger then follows exactly the saved window, and nothing is left behind |
| both | offer two windows again |
| neither | stay with the first timer only (as built) |

## What the panel shows

Built: the first timer's hours, editable (one window, on or off), and a second timer's set
elsewhere, shown with its sentence. The panel models the charger, its timers and its switch, and
never the app's presets, which VESTA cannot see. With an app household, the charger holds at most
one timer (the active preset's) and the switch says whether a preset is active, so "one window,
on or off" fits; two windows do not, since the app never makes them.

Proposed, not built yet:

- **Hours changed in the app** show as read from the charger ("Hours read from the charger just
  now"), as today. When they differ from what was last saved from the panel, the panel can say
  they were changed outside this screen. The driver may supply the words "in V2C's app or on its
  website"; the panel's own words stay brand-free.
- **A free hint that they changed.** The local `Timer` switching (seen in every reading, no cloud
  call) is likely the app activating or deactivating a preset. The panel could then mark the hours
  as possibly changed and offer to read them, rather than spend cloud calls by itself.
- **No hours set.** The switch should not offer "on": what the charger does with its schedule on
  and no timer set is not known.
- **After a save**, once step 1 below is known: say whether the app will go on showing its own
  preset (for example "These hours replace the ones V2C's app set; the app may still show its
  own").

## What the owner can try (each step ends as it began)

Everything below uses the household's own app and V2C's website, plus readings
(`vesta-hubd v2c-hours --config <config.json>`, step 2 of the live check: one cloud call, writes
nothing). The tool writes nothing in steps 1 to 4. Step 1 comes first because it also proves that
one tap in the app puts the hours back.

1. **Does the app show hours written from elsewhere, and does one tap restore them?**
   - With the app's preset active, change the first timer's end by one minute **on the website**
     ("Programar carga"), and save there.
   - Look at the app: does the preset show the new minute, its own hours, or appear inactive?
   - Run a reading.
   - In the app, deactivate the preset and activate it again, then run a reading. Is the first
     timer back to the preset's hours?
2. **Does deactivating clear the first timer, or only switch the schedule off?** Deactivate the
   preset in the app, then run a reading. The first timer with days `"8"` means it clears it; the
   preset's hours with `Timer` = 0 mean it only switches off.
3. **Does the app touch the second timer?**
   - With no preset active (schedule off, so stored hours do nothing), set the **second** timer on
     the website to a window inside the preset's hours, for example one hour in the middle of it,
     every day. The charger's hours then do not change even while the preset is active.
   - Run a reading: the second timer shows that hour.
   - Activate the preset in the app, then run a reading. The second timer unchanged means the app
     leaves it alone; days `"8"` means it clears it; the preset's hours mean it writes both.
   - Deactivate the preset, then run a reading: what happened to the second timer this time?
   - Clear the second timer on the website (deselect its days), then run a reading: it is not set
     again.
4. **The other preset.** Activate it in the app, then run a reading. Does it go into the first
   timer too, leaving the second alone? Then activate the usual preset again.
5. **Can a timer be cleared through the cloud?** This needs a small new request in the tool's
   closed list (days `"8"`, 00:00 to 00:00, the cloud's own "not set"), so it is **not possible
   yet**, and only worth building if two windows are wanted. Its safe form:
   - with the schedule off and no preset active, the second timer is first set on the website
     (as in step 3);
   - the tool writes days `"8"` to `timerId` 1 and reads.
   - Cleared, refused or anything else: each leaves a state the website undoes.

Steps 1 to 4 spend about ten of the day's calls. Send back the readings' output and what the app
showed in step 1.

**The experiment's "no timer set" case no longer runs.** It stored a timer with `timerId` 1 so
that one write would answer the numbering under either guess. The numbering is known (0/1), and
that write would have landed in the second timer, the one the app never shows. With no timer set,
the tool now writes nothing and says how to get one set (one tap in V2C's app), so that the
reversible case can run instead.
