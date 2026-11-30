# The owner's real test of away from home

How the owner runs the real test of [`away-from-home.md`](away-from-home.md) (section 8, items 1 to 18) alone, at home, in one afternoon. The home runs on the Mac, and the iPhone uses it at home on the Wi-Fi and away from home on its mobile data. It answers the questions the design could not answer without a real home, a real carrier and a real iPhone.

**About four hours**, in two sittings if needed: steps 0 to 8 (about 2 h 15), then steps 9 to 15 (about 1 h 45, with the optional step 12b). Going outside is not needed: turning the iPhone's Wi-Fi off puts it on mobile data, which is away from home for the link. A walk during step 7 is welcome, not required.

**Nothing here was run, built for the iPhone or installed on it before the owner's go-ahead.** Step 0 builds the iPhone app and puts it on the iPhone: that is the owner's call each time.

## What it settles: today's open facts

Each step below names the facts it settles.

| | Today | Settled by |
|---|---|---|
| **F1** | Whether the home has a global IPv6 address, and whether its IPv4 mapping varies by destination (the carrier-grade NAT of section 7). Unknown: "it has to be measured". | the home's network report, steps 1 and 7 |
| **F2** | The same for the iPhone on mobile data. Unknown. | the iPhone's network report, step 7 |
| **F3** | Whether a connection from mobile data becomes direct, after how long and on which family. Also the share of time on a relay over half an hour, every switch, and the round trip on each path. Unknown; on one machine it turns direct within a second. | steps 3, 5 and 7 |
| **F4** | Whether the relays' names resolve, through the system's resolver only, on the Mac and on the iPhone, and whether the relays answer. Unknown (section 9, item 4). | steps 1, 5 and 10 |
| **F5** | What the home sends outside the home network. Switched on: one TLS connection to one relay, DNS questions for the relays' names only, nothing to `dns.iroh.link`. Switched off: no connection outside. Tested on loopback, not on a real network. | steps 1 and 9 |
| **F6** | Whether iOS asks its Local Network question, or blocks anything, on mobile data. Since iOS reports mobile data, the iPhone sends nothing to the home's own addresses there; only iroh's own probes on a connection through the relay may still try them (section 5). Unknown. | step 6 |
| **F7** | How long the iPhone takes to be live again: after its Wi-Fi goes off, back on the home's Wi-Fi, after the switch, after the home restarts, and after a minute in the background. Also the time from a tap to the light being on from mobile data. Unknown. | steps 5, 6, 9, 11 and 12 |
| **F8** | Whether the head start of 1 s is right on a real phone. At home, the home network should answer well within it, so plan B never starts for nothing. On a Wi-Fi that is not the home's, plan B should start when it ends, and the panel be live soon after. A guess until now. | steps 3 and 14 |
| **F9** | Removal, pairing from away, the switch, and "Open doors only at home", on a real iPhone on mobile data. Tested on one machine only. | steps 8, 9 and 13 |
| **F10** | Face ID failing closed. In particular, whether the passcode typed after a Face ID lockout opens a door: Apple does not document it (section 3). | step 4 |
| **F11** | The check tied to the faces set up: a new Face ID appearance keeps doors shut, and the settings PIN at home brings them back. Not run on a phone yet. | steps 2, 13 and 15 |

**Not in this run, and why:**
- **Item 14** (a guest's iPhone) needs a second iPhone.
- **Item 15** (the Android tablet overnight) needs an Android tablet.
- **The Android half of item 17**, and whether the relays' names resolve on Android (section 9, item 4), need Android devices.

## What the builds must contain

**The code:** `main` at or after the pull request that adds this document. It includes:
- #35 and #36 (the gate, the home's endpoint for away);
- #40 (the phone's side);
- #41 (the phone's biometric prompt);
- #44 (the switch, the doors, the words);
- #51 (the tied check);
- the measurement log (`vesta-link`'s `measure.rs`), with a line for each attempt to reach the home;
- the kind of network on iOS (the system's path monitor), which keeps an iPhone on mobile data off the home's own addresses and brings the head start into this test.

Check with `git log --oneline -1` in the repository.

**The home on the Mac:** a debug build of `vesta-hubd`, run from the repository.
- It runs the development home: simulated lights, a "Front Door", a "Garage Door" and more, so there is a door to open, and nothing real is touched.
- With `--data-dir`, phones join it for real, through the real link.
- It offers n0's relays because `VESTA_RELAYS=default` says so (the owner's decision 5: n0's relays for development and testing).
- It writes the measurement log because `VESTA_MEASURE=1` says so.
  - Every 10 s, a line about each phone's path, and one about the home's network.
  - The log holds the kind of each address, never the address, and a relay's name only when it is n0's.
- A port nothing else uses: 18700 (never 8080, 18450 or 18620).
- Its own folder, `~/vesta-real-test/home`, never the folder of the owner's own home. `--dev` marks the folder, and a real home never opens it.

**The iPhone app:** a debug build for the iPhone, built with `VESTA_MEASURE=1` so that it writes the same log (an app on a phone has no environment of its own; it takes the setting from its build).
- It is signed with what the Mac already has (the README, "iOS and iPadOS"), and no Apple account is touched.
- It needs the iPhone in Developer Mode, paired with the Mac.
- It needs no relay setting: the iPhone learns the relays from the home, at home.

**Not needed:** no change to the router, no port forwarding, and no account anywhere.

## Before starting (10 min)

- **The iPhone:**
  - charged;
  - mobile data on, with some data allowance (half an hour of the panel is a few megabytes);
  - Face ID set up;
  - Developer Mode on (Settings, Privacy & Security);
  - during the test, Auto-Lock set to "Never" (Settings, Display & Brightness), and put back afterwards.
- **The Mac:** on power, on the home's Wi-Fi or cable, and its lid kept open. `caffeinate` keeps it awake, but a closed lid still puts a MacBook to sleep.
- **Read step 15 now.** It adds a second appearance to the iPhone's Face ID, which iOS removes only by setting Face ID up again. That changes Face ID for **every app on the iPhone**: banking apps and password managers that tie their keys to the faces set up will ask to sign in again, or for Face ID to be turned on again. Step 15 can be skipped.
- **A stopwatch** (the iPhone's clock is fine, or another phone's).

## The steps

### Step 0: build and start (30 min)

In Terminal, in the repository (`cd` to it first in every new Terminal window):

```sh
git log --oneline -1                     # at or after the pull request that adds this document
(cd web && pnpm install --frozen-lockfile && pnpm build)
mkdir -p ~/vesta-real-test
date '+%Y-%m-%d %H:%M:%S' > ~/vesta-real-test/started.txt   # when the test began, for the iPhone's log
xcrun devicectl list devices             # the iPhone's name, for <the iPhone> below
```

The iPhone app. This puts a build on the iPhone: only with the owner's go-ahead.

```sh
(cd apps/tauri &&
  VESTA_MEASURE=1 APPLE_DEVELOPMENT_TEAM=<your team id> ./scripts/ios-build.sh --debug &&
  xcrun devicectl device install app --device "<the iPhone>" \
    src-tauri/gen/apple/build/vesta-app_iOS.xcarchive/Products/Applications/VESTA.app)
```

**Optional: to see the home's DNS questions (F5).** This needs the Mac's password. In a Terminal window of its own, **before** the home starts, since names are looked up at start:

```sh
sudo tcpdump -n -l -i any port 53 > ~/vesta-real-test/dns.txt
```

**The home**, in a Terminal window of its own, which stays open through the whole test:
- `caffeinate -i` keeps the Mac awake while the home runs;
- `NO_COLOR=1` keeps the log file plain text;
- `RUST_LOG=info` makes sure the lines are not filtered out.

```sh
NO_COLOR=1 RUST_LOG=info VESTA_RELAYS=default VESTA_MEASURE=1 caffeinate -i \
  cargo run -p vesta-hubd -- --dev --data-dir ~/vesta-real-test/home --ui web/dist --port 18700 \
  2>&1 | tee -a ~/vesta-real-test/home.log
```

- **See:**
  - `phones can use this home away from home, through these relays`, with the relays' names;
  - `the measurement log is on`;
  - the development warning about `--dev --data-dir`, which is expected here.
- **The wall panel** is the Mac's browser at `http://127.0.0.1:18700`. If it asks, choose a settings PIN, and keep it for the test.

### Step 1: the home switched on, seen from outside (10 min) — item 2; F1, F4, F5

In a second Terminal window, in the repository:

```sh
P=$(lsof -t -nP -iTCP:18700 -sTCP:LISTEN)    # the test home, found by its port
lsof -nP -a -p "$P" -iTCP:443                 # its connections to port 443
grep vesta::measure ~/vesta-real-test/home.log | grep 'network report' | tail -3
```

- **See:**
  - exactly one connection to port 443, `ESTABLISHED`: the relay;
  - after about 30 s, `network report` lines from the home (`side="home" through="away"`).

  The measurement lines look like these, with no address in them:

  ```text
  INFO vesta::measure: path in use side="home" through="away" path="relay" rtt_ms=84 paths=2
  INFO vesta::measure: network report side="home" through="away" udp_v4="yes" udp_v6="no" global_v4="yes" global_v6="no" mapping_varies_v4="no" mapping_varies_v6="?" relay="<one of n0's relays>"
  ```
- **Write down:** `global_v4`, `global_v6`, `mapping_varies_v4` and `mapping_varies_v6`, and the relay's name (F1, F4).
- **If tcpdump runs:** stop it (Ctrl-C in its window), then `grep -i -E 'iroh|n0' ~/vesta-real-test/dns.txt`.
  - Only the relays' names may appear, and never `dns.iroh.link` (F5).
  - The file holds every DNS question the Mac asked meanwhile: keep it out of the repository.

### Step 2: add the iPhone at home (10 min) — F11 (joining)

- **Do:**
  - On the panel: Settings, Phones, "Add a phone", "Can change settings" (an admin's phone: step 9 needs one), the settings PIN.
  - On the iPhone, on the home's Wi-Fi: scan the code **in the VESTA app**. The Camera app would open the link in Safari: the app has no claim on that address yet (README).
- **If iOS asks to find devices on the local network:** "Allow". Without it the iPhone reaches the home only the long way, even at home, and steps 3 and 12 would read wrong. Settings, VESTA, Local Network shows it.
- **See:** "<home> is ready", then the home, and on the home "One more step: confirm it's you".
- **Do:** "Confirm it's me", then Face ID.
- **See:** "Done: this phone checks it's you before opening doors."
- **Check that the iPhone writes its log,** before relying on it in step 7:
  - with the iPhone connected to the Mac by cable, open Console, select the iPhone in the sidebar, "Start", and search `measure`;
  - a VESTA line `the measurement log is on` should be there (open VESTA again if not);
  - if it never comes, the build did not get `VESTA_MEASURE=1`. The home's own lines still settle most of step 7; only F2 needs the iPhone's.

### Step 3: at home (5 min) — item 3; F3 (the baseline), F8

- **Do:** close VESTA (swipe it away in the app switcher) and open it again, on the home's Wi-Fi: a fresh first try at the home, for F8.
- **Do:** switch a light on and off from the iPhone.
- **See:** in the home's log, `path in use` lines with `side="home" through="home" path="home-network"`.
  - A home network with global IPv6 addresses shows `home-network` too, by its prefix.
  - The iPhone's own lines (step 7's collection) say `through="home-network"`. That way has no relay: the iPhone contacts none at home.
- **Write down:** the round trip (`rtt_ms`), from three lines.
- **Later, in the iPhone's log** (read after step 8 and at the end), the `attempt` lines from opening VESTA again (F8):
  - `network="local"`;
  - `way="home-network" what="started"`, then `way="home-network" what="connected"` with its `after_ms`: well under 1000 is what the head start counts on;
  - no `way="plan-b" what="started"`: plan B never started for nothing.

### Step 4: Face ID failing closed (15 min) — item 16; F10

1. Open the Front Door from the iPhone. Face ID is asked, and the door opens only after it.
2. Open it again and cancel the prompt: nothing opens and nothing is said.
3. Open it again and make Face ID fail until it locks: someone else's face, several times over (covering the camera may not count as a try).
   - The iPhone says "Too many tries".
   - **Whatever iOS asks for next, including the passcode, the door does not open** (F10).

   Unlock the iPhone with its passcode on its own lock screen before going on.
4. Settings, VESTA, Face ID off. Open the door: the iPhone says it cannot confirm. On the panel, the door opens. Turn Face ID back on for VESTA.

### Step 5: Wi-Fi off (10 min) — item 4; F3, F4, F7

- **Do:** on the iPhone, Settings, Wi-Fi, off (the switch in Control Center leaves it half on). Start the stopwatch at once.
- **See:**
  - The panel is live again on the iPhone: write down the seconds (F7).
  - In the home's log, `through="away"` and `path="relay"`, and perhaps `path="direct-ipv4"` or `"direct-ipv6"` some seconds later (F3).
- **Do:** switch a light on.
- **Write down:** the seconds from the tap to the panel saying it is on (F7).
- **Later, in the iPhone's log:**
  - `the network in use, as the system says kind=Mobile`;
  - then only `way="plan-b" what="started" why="mobile-data"`: no `way="home-network"` line, nothing sent to the home's own addresses on mobile data.
  - Rarely, the connection at home ends a moment before iOS says mobile data: one `way="home-network" what="started"` line with `network="local"` comes first, then `interrupted`, and the next round is the one to read.

### Step 6: iOS on mobile data (10 min) — item 13; F6, F7

- **See:** whether iOS showed any question about the local network, at any moment since step 5 (F6).
- **Do:** press the side button (the iPhone sleeps), wait one minute, then open VESTA.
- **Write down:** the seconds until the panel is live (F7).
- **Only if the iPhone has a VPN, or another phone can join this iPhone's hotspot** (optional, 5 min each):
  - Turn the VPN on, or the hotspot on with another device joined.
  - Read the iPhone's log line `the network in use, as the system says`, and write down its `kind`.
  - Mobile data under a VPN gives `Mobile` or `Unknown`; the iPhone's own hotspot gives `Mobile`, or `Unknown` if iOS lists the hotspot as a network of its own. Never `Local` on mobile data alone.
  - Turn it off again.

### Step 7: half an hour on mobile data (40 min) — item 5; F1, F2, F3

- **Do,** in the second Terminal window, to mark where the half hour starts:

  ```sh
  echo "== step 7 start $(date)" >> ~/vesta-real-test/home.log
  ```

- **Do:** leave VESTA open on the iPhone, on mobile data, for 30 minutes. A walk is welcome.
- **Do,** when it is over:

  ```sh
  echo "== step 7 end $(date)" >> ~/vesta-real-test/home.log
  ```

- **The home's side, read:**

  ```sh
  cd ~/vesta-real-test
  sed -n '/== step 7 start/,/== step 7 end/p' home.log | grep vesta::measure | grep 'path in use' |
    grep 'through=.\?away' > away-paths.txt
  wc -l < away-paths.txt                                    # lines: one every 10 s
  for kind in relay direct-ipv4 direct-ipv6; do echo "$kind: $(grep -c "path=.\?$kind" away-paths.txt)"; done
  grep -o 'rtt_ms=[0-9][0-9]*' away-paths.txt | cut -d= -f2 | sort -n |
    awk '{a[NR]=$1} END {print "round trip ms: min", a[1], "median", a[int((NR+1)/2)], "max", a[NR]}'
  grep -o 'path=.\?[a-z0-9-]*' away-paths.txt | uniq -c   # stretches on one path: each new line is a switch
  ```

- **The iPhone's side,** with the iPhone connected to the Mac by cable:
  - **Console:** select the iPhone in the sidebar, "Start", and search `vesta::measure`.
  - **Or afterwards:**

    ```sh
    sudo log collect --device --last 2h --output ~/vesta-real-test/iphone.logarchive
    sudo log show --info --archive ~/vesta-real-test/iphone.logarchive \
      --predicate 'eventMessage CONTAINS "vesta::measure"' > ~/vesta-real-test/iphone.txt
    ```

- **Write down:**
  - the share of lines on a relay, and on each direct family;
  - when the first direct line came, if one did;
  - each switch, and the round trips (F3);
  - the iPhone's `network report` with `through="plan-b"` (`side="phone"`): `global_v4`, `global_v6`, `mapping_varies_v4`, `mapping_varies_v6` (F2).

### Step 8: a door from mobile data (10 min) — item 11; F9

- **Do:** open the Front Door from the iPhone, still on mobile data.
- **See:** Face ID, then the door opens.
- **Do:** on the panel, Settings, Phones, "Open doors only at home": Yes, with the settings PIN.
- **Do:** open the door from the iPhone.
- **See:** Face ID is asked first (the iPhone does not know yet); then "Front Door can only be opened at home."
- **Do:** put "Open doors only at home" back to No.
- **The end of the first sitting:** collect the iPhone's log so far (steps 3 and 5), with the iPhone connected to the Mac by cable:

  ```sh
  sudo log collect --device --start "$(cat ~/vesta-real-test/started.txt)" --output ~/vesta-real-test/iphone-1.logarchive
  ```

### Step 9: switched off, and on again (15 min) — items 1 and 10; F5, F7, F9

- **Do:** on the panel, "Use it away from home": No, with the settings PIN. The iPhone stays on mobile data.
- **See:**
  - **On the iPhone, within seconds:** that for now the home can only be used at home, on its Wi-Fi, and, since this is an admin's phone, how to turn it back on.
  - **On the Mac:** `lsof -nP -a -p "$P" -iTCP:443` shows nothing: no connection to the relay any more (F5). The home's own listener and the browser's connections to it are on the Mac and stay.
- **Do:** "Use it away from home": Yes again.
- **See:** the iPhone stays "only at home" while it is away.
  - It was told the home had no relay any more, and it learns the relays again only at home (section 2).
  - Turn its Wi-Fi on, **until the panel is live on the Wi-Fi and the home's log has a `through="home"` line; then wait 10 s more**.
  - Turn the Wi-Fi off: the panel is live again on mobile data.
- **Write down:** the seconds for each (F7).

### Step 10: the relays out of reach (15 min) — item 12; F4

The design asks for the Mac's firewall. A simpler equivalent: give the home a relay that cannot be reached.

- **Do:**
  1. In the home's window, Ctrl-C.
  2. Start it again with `VESTA_RELAYS=https://relay.invalid` in place of `VESTA_RELAYS=default`, the rest unchanged.
  3. On the iPhone, Wi-Fi on until the panel is live on the Wi-Fi and the home's log has a `through="home"` line, wait 10 s more, then Wi-Fi off.
- **See:**
  - at home, everything works;
  - on mobile data, the iPhone says it cannot reach the home: check that it has internet, or the wall panel may be off.
- **Do,** to put things back:
  1. Ctrl-C, and start the home again as in step 0.
  2. On the iPhone, Wi-Fi on again the same way (live on the Wi-Fi, a `through="home"` line, 10 s more), then off.
  3. **Check that the panel is live on mobile data** before step 11.

### Step 11: the home restarted while the iPhone is away (5 min) — item 7; F7

- **Do:** with the iPhone on mobile data and the panel live, Ctrl-C the home, start it again as in step 0, and start the stopwatch.
- **Write down:** the seconds until the iPhone's panel is live again.

### Step 12: Wi-Fi on again (5 min) — item 6; F7

- **Do:** turn the iPhone's Wi-Fi on, and start the stopwatch.
- **See:** in the home's log, `through="home" path="home-network"` lines again, and `connection ended` for the `through="away"` one.
- **Write down:** the seconds.

### Step 12b: no internet at home (10 min, optional) — section 6

With the iPhone on the home's Wi-Fi and its mobile data on, this checks that a home without internet stays usable at home. It cuts the internet for everyone at home for a few minutes.

- **Do:** unplug the cable from the router to the wall (the internet), and wait a minute.
- **See:**
  - The iPhone's panel still works: switch a light.
  - Later, in the iPhone's log, `the network in use` never says `kind=Mobile` while the home's Wi-Fi is joined.
- **Do:** plug the cable back in.

### Step 13: removed while away, and a code from away (15 min) — items 8 and 9; F9, F11

1. The iPhone on mobile data. On the panel, Settings, Phones, remove the iPhone (with the settings PIN).
   - **See:** the iPhone is cut off at once and says it cannot reach the home.
2. Turn its Wi-Fi on.
   - **See:** it says it was removed from the home.
3. Turn its Wi-Fi off. On the panel, "Add a phone"; scan the code in the VESTA app, the iPhone on mobile data.
   - **See:** "You need to be at home, on the same Wi-Fi", and the panel lists no new phone.
4. Turn the Wi-Fi on and add the iPhone again, "Can change settings" as before. **At "One more step", choose "Not now"**: step 15 needs a phone not tied yet.

### Step 14: a Wi-Fi that is not the home's (15 min) — item 18; F8

The head start: how long the iPhone gives the home network before trying the relay too.

- **Do,** for one clean first try on that Wi-Fi:
  1. Close VESTA (swipe it away in the app switcher).
  2. Turn mobile data off (Settings, Mobile Data), so that iOS does not carry the traffic over it while the Wi-Fi changes.
  3. Join a Wi-Fi that is not the home's: the router's guest network, if it keeps guests apart from the home network; or someone else's personal hotspot (not this iPhone's own).
  4. Open VESTA, and start the stopwatch.
- **See:** the panel is live. **Write down** the seconds (F7, F8).
- **Later, in the iPhone's log,** the `attempt` lines from opening VESTA:
  - `network="local"`: a Wi-Fi, which may be the home's;
  - `way="home-network" what="started"`;
  - then `way="plan-b" what="started"` with `why="head-start-over"` at about `after_ms=1000`, or earlier with `why="home-network-failed"` if the home's addresses refused at once;
  - then `what="connected"`, and which way.
- **Write down:** each line's `after_ms` (F8).
  - The head start is right if the iPhone was live soon after plan B started.
  - It is also right if, at home (step 3), the home network connected well within it.
- **Do:** back to the home's Wi-Fi, and mobile data on again.

Item 14 of the design (a guest's iPhone) needs a second iPhone, and item 15 an Android tablet. For the day there is one.

### Step 15: the check tied to the faces set up (20 min) — item 17; F11

**This changes the iPhone's Face ID, for every app on it** (see "Before starting"). Skip 15c to 15e if that is not wanted.

- **15a. Not tied yet:** turn the iPhone's Wi-Fi off first.
  - **See:** the home's screen shows "One more step".
  - **Do:** open the Front Door. **See:** it is not opened, and the iPhone says to confirm once at home.
  - **Do:** "Confirm it's me". **See:** "Do this at home, on its Wi-Fi."
- **15b.** Wi-Fi on.
  - **Do:** "Confirm it's me", then Face ID. No PIN is asked.
  - **Do:** open the door. **See:** it opens after Face ID.
- **15c.** Settings, Face ID & Passcode, "Set Up an Alternate Appearance", done with the owner's own face.
  - **Do:** back in VESTA, open the door.
  - **See:** no Face ID prompt; the iPhone says the faces or fingerprints set up on it changed. The same on mobile data.
  - **See:** the panel still opens the door.
- **15d.** At home, "Confirm it's me".
  - **See:** the settings PIN is asked first.
  - **Do:** type a wrong one. **See:** the panel shows "A wrong settings PIN was typed on <the iPhone's name>".
  - **Do:** type the right one. **See:** the panel shows "The settings PIN was typed on <the iPhone's name> so it can open doors again"; then Face ID.
  - **Do:** open the door. **See:** it opens after Face ID.
- **15e. Optional:** reset Face ID and set it up again. VESTA says the faces changed again, and 15d brings it back.

### Afterwards (10 min)

- **The iPhone's whole log**, with the iPhone connected to the Mac by cable, for the `attempt` lines of steps 3, 5 and 14 (back home, in step 12, the iPhone tries the home network from within its connection, which writes no `attempt` line):

  ```sh
  sudo log collect --device --start "$(cat ~/vesta-real-test/started.txt)" --output ~/vesta-real-test/iphone-all.logarchive
  sudo log show --info --archive ~/vesta-real-test/iphone-all.logarchive \
    --predicate 'eventMessage CONTAINS "vesta::measure" OR eventMessage CONTAINS "the network in use"' \
    > ~/vesta-real-test/iphone-all.txt
  grep -E 'attempt|the network in use' ~/vesta-real-test/iphone-all.txt
  ```

- Ctrl-C the home.
- Auto-Lock back to what it was.
- In VESTA on the iPhone, "Remove this home". Deleting the app instead would leave the home's key in the iPhone's Keychain.
- Keep `~/vesta-real-test` until the results are written down; it holds nothing of the owner's own home.

## The results sheet

Copy into the design, section 7 ("What the first real test must measure") and section 8, with **no addresses and no names**:
- "the home's carrier" and "the phone's carrier", never their names;
- `yes` or `no` for global addresses, never the address.

The `vesta::measure` lines can be pasted as they are: they hold no address, and name only n0's relays.

| | Result |
|---|---|
| Date, iOS version, the iPhone's model | |
| F1: the home: `global_v4` / `global_v6` / `mapping_varies_v4` / `mapping_varies_v6` | |
| F2: the iPhone on mobile data: the same four | |
| F3: half an hour: lines on a relay / direct IPv4 / direct IPv6 (%); the first direct line after (s); switches; the round trip (ms) at home and on each path, min / median / max | |
| F4: the relay the home is on; did the iPhone reach it | |
| F5: switched on: connections to port 443 (one?); DNS names seen; `dns.iroh.link` seen? Switched off: any connection to port 443? | |
| F6: any question or block from iOS on mobile data | |
| F7: live again after Wi-Fi off / Wi-Fi on / switched back on / the home restarted / a minute in the background (s); tap to "on" from mobile data (s) | |
| F8: at home (step 3), the home network connected after (ms), plan B started (yes/no); on another Wi-Fi (step 14), plan B started after (ms) and why, live after (s) | |
| No internet at home (step 12b, optional): the panel still worked at home? any `kind=Mobile`? | |
| F9: removed while away (at once?); a code from away (refused, nothing listed?); switched off (seconds to "only at home"); "only at home" for doors | |
| F10: Face ID lockout: did anything, the passcode included, open the door? | |
| F11: 15a to 15e as expected? | |
| Anything else seen | |
