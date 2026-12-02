# The home remembers what happened ("Activity")

Status: **design, docs only; waiting for the owner's decisions ([Decisions](#decisions-for-the-owner)), revised after an adversarial review ([findings and answers](#adversarial-review)).** Nothing a household can see changes with this document. The record itself is built in small pull requests ([the plan](#the-plan)): steps 2 and 3 build only what needs no decision of the owner's, and **nothing that records who opened a door is built before the owner answers [D4](#decisions-for-the-owner)**. The screens are not built here: the interface is being redesigned, and a prototype of the section is being made on that design with made-up data; [section 12](#12-for-the-screens) is what it will be wired to.

## Why
The owner, looking at the panel: "el sistema de notificaciones es ahora un poco de ir por casa, no? además no tenemos una sección para ver todas las grabaciones y tal, como en el tesla" (the notices feel home-made, and there is no place to see everything that was recorded, as a Tesla has). His standing bar is a car's software: few notices, each one leads somewhere, and what happened is still there to look at days later.

What is there today:
- **The home keeps a list of notices** (`crates/vesta-hub/src/notices.rs`, [`invitations.md`](invitations.md), "What the others are told, and where"): what admins must see about phones and invitations, kept 30 days in `notices.json`, a "seen" mark per viewer, who did it. Admins only.
- **A ring is a live message** on the WebSocket (`event`, `doorbell.pressed`). The Hub keeps none: the page remembers a ring for two hours and forgets it when it reloads.
- **"Not responding" and "low battery"** are worked out by the page from the present state. Nothing records that a thing stopped responding at 03:10 and came back at 07:45.
- **Nothing else is kept**: a door opened from a phone, the car finishing its charge, the robot finishing.
- [`cameras.md`](cameras.md) (designed, not built) expects a ring to make one notice that carries its recording's id, and a list "What happened at the door". [`notifications.md`](notifications.md) and [`project-server.md`](project-server.md) design notices that reach a phone with VESTA closed.

So the screens cannot be better than a list of three pills: the home has no memory. This design gives it one, and makes it the one thing every screen, every phone and every notice reads.

## What is already decided
Not reopened here; the design is built on it.
- **`AGENTS.md`**: rule 1 (no brand reaches the Hub's API or the screens: everything here is said in capabilities and endpoint types); rule 2 (the screens talk to the Hub's API only); rule 7 (VESTA adds, it is never the only way: the bell rings in the house whether or not anything is recorded); rule 8 (roles Admin, Member, Guest; the API never carries device secrets, driver names or driver config); rule 9 (the API carries no sentences; the web writes them, in English and Spanish, with the glossary).
- **The notices' properties** ([`invitations.md`](invitations.md), decided by the owner on 2026-11-30, built in `notices.rs`): a viewer is whoever the request comes from, never something the request says, so marking something seen on one viewer never clears it on another; 30 days whatever anyone marks; some kinds never pushed out by a flood of the kinds anyone with the PIN can make; who made, let in, refused or cancelled an invitation is kept and shown to admins; "Seen" needs no PIN; unseen notices are shown on the panel's main screen until someone there taps "Seen".
- **The Hub's files on Android** (#72, [`pairing.md`](pairing.md), "The hub's secrets on Android"): the app backs up and transfers nothing (`allowBackup="false"` and data extraction rules that exclude every domain); the home's key alone is sealed by the Keystore, and the other files in the home's folder (the notices among them) are plain `0600` files, "sealing them is later work, the same way".
- **Recordings** ([`cameras.md`](cameras.md)): a ring's notice carries the recording's id only; who may watch is checked on every request; guests never get a recording; on the panel anything older than the ring that just happened is behind the settings PIN.
- **Notices away from home** ([`project-server.md`](project-server.md), [`notifications.md`](notifications.md)): a push carries a kind, an opaque id, the home's opaque id and a time, sealed for one phone and padded to one size; the project's server must not learn what happened; tapping opens VESTA, which reads the details from the home.

## The design in one paragraph
The Hub keeps **one record of what happened at home**, `activity.json` in the home's folder, written the way `notices.json` is (`0600`, atomically, off the path that records), and **today's notices become one kind of it**: the old calls keep answering exactly as before, as a view of the same record. Each item is **a kind, a time and its fields, never a sentence**: which thing (its id and its name then), how many times, until when, how much. The Hub records **what things say about themselves** (a ring, a thing that stopped responding and answered again, a low battery, a thing that needs help, the car that finished charging, the robot that finished), **what VESTA did that opens the home** (a door, gate or garage opened or closed through VESTA: after the owner decides who is kept, [D4](#decisions-for-the-owner)), **what changed about who can use the home** (today's notices) and **when VESTA itself was not running**. It **never** records lights, switches, plugs, fans, blinds, temperatures, presence or doors opened by hand: that is noise, and it is a record of people's movements inside their own home. **The Hub gives each item a weight** (needs someone now, worth knowing, only recorded), so the panel, a phone and a notice to a closed app agree. **Who sees what** is decided by the Hub on every request: admins everything; others who live there everything but the notices about phones and invitations; guests nothing from the record; the panel, with nobody signed in, the last 24 hours, and the rest behind the settings PIN. Something that repeats is **one item that counts**, not four hundred; every thing has its own share of the record, so a misbehaving device can only push out its own past; items are kept 30 days. **Nothing leaves the home**: no export, no copy in a backup, and a notice to a closed app carries the item's kind and id, never its fields.

## 1. What the household sees
In the glossary's words (rule 9): nothing here says event, endpoint, capability, record, server or log. The section is **"Activity"** / **"Actividad"**; an item is something that happened. The sentences are in [section 12](#12-for-the-screens).

- **Someone rings.** The bell rings in the house, as always (rule 7). The panel shows the ring as it does today, phones with VESTA on screen too. The ring is now also **kept**: on the panel and on the phones of those who live there, Activity shows "Someone rang" with the door and the time, and a second press within a minute counts on the same line ("2 times"). When recordings exist, the same line leads to the recording ([section 10](#10-recordings-and-notices-away-from-home)).
- **Coming home.** Sam was out all afternoon. On the panel, a quiet banner: "2 new". Activity, by day: "Someone rang · Front door · 16:20", "Kitchen plug wasn't responding · from 15:02 to 15:40". Touching the plug's line leads to the plug.
- **Days later.** On a phone, Activity lists the last 30 days by day, newest first; it can be narrowed to one kind ("Rings"). On the panel, without the settings PIN, the list shows the last 24 hours; "Show older" asks for the PIN.
- **Something that keeps happening.** A plug that drops off the Wi-Fi forty times one evening is one line, "Kitchen plug wasn't responding · 40 times · from 19:02 to 22:15", not forty.
- **VESTA was off.** After a power cut, one line says so: "VESTA wasn't running · from 03:10 to 07:45. Anything that happened then isn't here."
- **What admins see besides.** Today's notices (a phone let in, a phone used away from home for the first time, invitations), in the same list, still shown on the panel's main screen until someone there taps "Seen", as today.
- **What is never in it.** Which lights were on, when the blinds moved, who came home, which doors were opened by hand.

## 2. What the home records, and what it never does

### The line
An item is kept when **someone would want to look at it later** and it is **about the home and its things, not about what people do inside it**:
1. **What a thing says about itself**: it rang, it stopped responding, its battery is low, it needs help, it finished its job.
2. **What VESTA did that opens the home**: a door, gate, garage or lock opened or closed through VESTA. VESTA knows it did it; it never knows, and never records, who opened a door by hand.
3. **What changed about who can use the home**: today's notices.
4. **VESTA itself**: it was not running, or it could not keep up.

Everything else is never recorded. Two reasons, and both matter:
- **Noise.** A home switches lights hundreds of times a day. A list where the ring is hidden among them is the list the owner is unhappy with.
- **Privacy inside the household.** Every switch, blind and presence sensor is a trace of someone moving through their own home: who got up at 04:00, who was in which room. The Hub is a computer in the hall that nobody in the household chose to be watched by. It does not keep that, for anyone, including admins.

### Kind by kind
In capabilities and endpoint types ([`capabilities.md`](capabilities.md)), never per brand (rule 1).

| Kind (API) | From | An item is made when | Counted, not repeated | Weight ([section 3](#3-three-weights)) | Step |
|---|---|---|---|---|---|
| `ring` | the `doorbell` capability's event `doorbell.pressed` | the doorbell rings | a ring within 60 s of the last one counts on the same item (`count`, `until`) | now | 2 |
| `not_responding` | a device's availability (`online`) | a thing that was answering has not answered for **2 minutes**, or stopped answering **3 times within an hour**; at start, a thing that has not answered **5 minutes** after the Hub started | it stops again within an hour of answering: the same item counts it; `until` is when it last answered, absent while it is still not answering | recorded; **worth knowing once it has not answered for 30 minutes straight** | 2 |
| `notice` | the link's events, as `notices.rs` keeps them today (invitations, a phone used away from home for the first time, notices missed) | as today | as today | worth knowing | 2 |
| `activity_missed` | the Hub itself | the part of the Hub that records fell behind the things (it is told it missed updates) | once until someone has seen it, as `notices_missed` | worth knowing | 2 |
| `battery_low` | the `battery` capability's `low` | `low` turns true | it turns true again within 24 h of turning false: the same item counts it | worth knowing | 3 |
| `needs_attention` | `robot_vacuum` status `error`, `ev_charger` status `error`, `lock` state `jammed` | the thing enters that state | it enters it again within an hour of leaving it: the same item | worth knowing | 3 |
| `charge_finished` | the `ev_charger` capability: `charging` then `connected` (the car stopped asking for power) | the first time in one plug-in; with the session's energy | a top-up before the car is unplugged changes the same item's energy | recorded ([D2](#decisions-for-the-owner)) | 3 |
| `cleaning_finished` | the `robot_vacuum` capability: `cleaning` or `returning`, then `docked` or `charging` | it reaches its base after cleaning; with the area and the time when the robot reports them | one per cleaning | recorded ([D2](#decisions-for-the-owner)) | 3 |
| `not_running` | the Hub itself (a heartbeat file) | at start, when VESTA was not running for **5 minutes or more** | one per gap | worth knowing | 3 |
| `phone_added`, `phone_removed`, `code_reused`, `pin_changed` | the link's `PhoneAdded`, the Hub's own removal, `CodeReused`, the settings PIN changed (today live alerts only, kept nowhere) | as today's live alerts | no | worth knowing | 3 (without who) |
| `opening` | a command VESTA ran: `lock.unlock`, `lock.unlatch`, `trigger.fire`, `cover.open` / `cover.set_position` on a `door`, `gate`, `garage_door` or `lock` endpoint (exactly `Command::is_sensitive`), and their closing counterparts `lock.lock`, `cover.close` on the same endpoints | the device accepted it, or the Hub refused it from away (`at_home_only`, `phone_prompt_required`) | no: each opening matters | recorded; worth knowing when refused | 4, after [D4](#decisions-for-the-owner) |
| `activity_deleted` | the Hub itself | an admin deleted the activity ([section 7](#delete-the-activity)) | no | worth knowing | 4, after [D7](#decisions-for-the-owner) |

**Never recorded:**

| Capability or source | Why |
|---|---|
| `on_off`, `level`, `color_temperature`, `color`, `fan` | Noise; a trace of who is in which room and when |
| `cover` on a `window_covering` (blinds, awnings) | The same: when someone got up, when the house closed for the night |
| `occupancy` (presence), `doorbell`'s own `occupancy.detected` | A record of people's movements, inside and in front of the home; movement triggers for recordings are a decision of their own in [`cameras.md`](cameras.md) |
| `contact` (a door or window opened by hand), `lock` state changed by key or by hand | Who came home and when, who opened which window: the most intimate record of all. VESTA records what it did, never what people did with their own doors |
| `temperature`, `humidity`, `power_meter` readings | Readings, not events; a history of them is a later feature with its own design (charts), not this record |
| Scenes activated | A scene is lights and blinds; "Good night" at 23:10 is the household's bedtime |
| A command that failed for the person who sent it | They saw it fail, on their own screen |
| A phone connecting or disconnecting, using the home from away (after its first time) | Where each person is |
| `ev_charger`: plugged in, unplugged, paused, started | When the car came and left. Only the end of a charge is kept, with its energy: what the household asks the charger for |
| `camera` | Recordings are their own list ([`cameras.md`](cameras.md)); a ring's item points to its recording |

Two kinds above say more than they seem to, and stay on purpose:
- **`cleaning_finished`** tells when the robot ran, which is often when nobody was home. It is what the household asked the robot to do, it is shown only to the household, and it is what the robot's own app shows.
- **`charge_finished`** carries the session's energy and when it finished, not when the car was plugged in (the session's length would say it).

### Counted, not repeated
A thing that does the same thing again and again makes **one item that counts**: `count` (absent when 1), `at` when it first happened, `until` when it last did (or, for something still going on, absent). The window for each kind is in the table. The item keeps its place in the list (its `at` never changes) and the screens hear it changed ([section 9](#the-websocket)).

## 3. Three weights
Decided by the Hub for each item, so the panel, a phone and (later) a notice to a closed app agree. The screens never work out a weight from a kind.

| Weight (API) | Means | The panel | A phone with VESTA open | A phone with VESTA closed (later, [section 10](#10-recordings-and-notices-away-from-home)) |
|---|---|---|---|---|
| `now` | Needs someone now: a ring | Wakes, shows the ring's overlay (as today) | Shows the ring at once (as today) | A notification with sound, to every phone that chose it |
| `worth_knowing` | Someone should look when they can | A quiet banner on the main screen until someone there taps "Seen" | A banner on the home screen until this phone has seen it | A quiet notification, to the phones that may see the item and chose it |
| `recorded` | Only in the list | Nothing until someone opens Activity | The same | Never |

- **"Now" means now.** A `now` item is treated as `worth_knowing` by every screen once it is 2 minutes old (the same 2 minutes as a ring's push in [`project-server.md`](project-server.md)). The list carries the Hub's own time (`now`) so phones count the 2 minutes on the Hub's clock, not their own.
- **A weight can rise, never fall.** A thing that has not answered for 30 minutes rises from `recorded` to `worth_knowing`; the screens hear the change. It never falls back when the thing answers: the household may still want to look.
- **Unseen** counts only items worth knowing or now. A `recorded` item has a seen mark too (a list can show what is new since this viewer last looked), but it never raises a banner.

## 4. Who may see what
Decided by the Hub on every request, from who the request comes from and their role **now** (`access.rs`'s rule: a phone's role is looked up again for every request and every WebSocket message). The roles are named as the app names them: "Can change settings" (admin), "Someone who lives here" (member), "Guest".

| Kind | Admin's phone | Member's phone | Guest's phone | The panel, nobody signed in | The panel, after the settings PIN (2 minutes) |
|---|---|---|---|---|---|
| `ring` | Yes | Yes | **No** (the ring itself, live, as today) | The last 24 hours | Yes |
| `not_responding`, `battery_low`, `needs_attention` | Yes | Yes | No | The last 24 hours, and any still going on | Yes |
| `charge_finished`, `cleaning_finished` | Yes | Yes | No | The last 24 hours | Yes |
| `not_running`, `activity_missed` | Yes | Yes | No | The last 24 hours | Yes |
| `notice`, `phone_added`, `phone_removed`, `code_reused`, `pin_changed` (about phones, invitations and the PIN) | Yes | **No** | No | The last 24 hours, and any **the panel has not seen** (as today) | Yes |
| `opening` | [D4](#decisions-for-the-owner) | [D4](#decisions-for-the-owner) | No | No | Yes |
| `activity_deleted` | Yes | Yes | No | Yes | Yes |

([D3](#decisions-for-the-owner) is this table.)

- **Admins**: everything. They run the home.
- **Members**: everything about the home and its things. **Not** today's notices about phones, invitations and the PIN: they are about running the home, members cannot act on them (only admins add, remove and let in phones), and some are private to whoever runs the home (an invitation for a friend). Today they are admins only (`GET /api/v1/notices`); that stays.
- **Guests: nothing from the record.** A guest is someone staying for a while, or a cleaner on Tuesdays. The record is the household's memory, including when visitors came. A guest still hears a ring live, as today (the WebSocket's `event`), and, once notifications exist, a ring's notification ([`notifications.md`](notifications.md) sends rings to guests): that opens the door's live view, if an admin allowed it ([`cameras.md`](cameras.md), D11), never the list. The guest's own doings are not recorded at all: a guest can open nothing (`access.rs`: no sensitive commands for guests). The other way, "only what they themselves did", would record a guest's own actions for nobody's benefit, and its only content would be openings, which a guest cannot make.
- **The panel** has no PIN in front of it: a visitor in the hall, a cleaner, a child reads it. With nobody signed in it shows **the last 24 hours** of what it may see (what happened today: who rang, what stopped working), every item still going on (a thing still not responding), and **every notice the panel has not seen**, of any age, as today: that is how the people at home see what was done from away ([`invitations.md`](invitations.md)). Anything older, and every opening, is behind the settings PIN, which opens the whole list to the panel for 2 minutes, as [`cameras.md`](cameras.md) does for older recordings. A wrong PIN counts against the PIN's own limit (`pin.rs`), as everywhere.
- **A wall panel that is an iPad paired as a phone** (the headless hub's topology) carries the role of whoever paired it, possibly an admin's, with no PIN in front of it. The Hub cannot tell it from a phone. Until pairing has a role of its own for a wall panel ([`cameras.md`](cameras.md) asks for the same), the advice for installers is to pair such an iPad as "Someone who lives here", which shows no notices about phones and, after [D4](#decisions-for-the-owner), no names on openings.
- **A removed phone** sees nothing from the moment it is removed: its requests fail and its open WebSocket closes (`access.rs`, `ws.rs`, as today). Its seen marks are dropped.
- **Development (`vesta-hubd --dev`)** is the panel, as for the notices.

## 5. Who did it
"The street door was opened from Sam's phone at 14:05" is useful to whoever runs the home: after a door was found open, it says whether it was one of the household's phones, and which phone to remove if one was stolen. It is also one member of a household watching another: a parent following a teenager, one partner the other. **This is the owner's decision ([D4](#decisions-for-the-owner)). Until he answers, nothing that records who is built.**

What is already decided stays: who made, let in, refused or cancelled an invitation is kept and shown to admins ([`invitations.md`](invitations.md)). That is about running the home (an admin's acts as an admin), not about the household's doors, and it is what lets the household see what a stolen admin phone did. The new kinds of step 3 about phones (`phone_added`, `phone_removed`, `pin_changed`) are built **without** who until D4 answers whether that rule extends to them.

The options, for openings:

| | (a) Kept, shown to admins only | (b) Kept, shown to everyone who lives there | (c) Not kept |
|---|---|---|---|
| What admins see | "Opened from Sam's phone, away from home, 03:12" | The same | "Opened from a phone, away from home, 03:12" |
| What members see | "Opened from a phone, away from home" | Who, for every opening | The same as admins |
| After a break-in with a stolen phone | Admins know which phone to remove | Everyone knows | Nobody knows which phone; admins remove every phone that could have done it, or ask around |
| Watching inside the household | Admins can follow members; members cannot follow admins. **Every member's phone is told once**, in plain words, that the people who can change settings see which phone opened a door | Everyone can follow everyone, children their parents included | Nobody can follow anyone |
| Kept | Who, for 7 days (shorter than the item's 30: enough to look into something, not a diary) | Who, for 7 days | Nothing |
| Cost | One more record of people; the sentence on members' phones; an admin can still be watched by another admin | The widest exposure; members see each other's comings and goings | A stolen phone opening the door at night leaves only "a phone"; the household removes phones blind |

**Recommended: (a), with who kept 7 days and every member told.** The item itself (that the gate was opened through VESTA, at home or from away, when) is kept 30 days and shown to everyone who lives there, because it is about the home's security, and "from away" is the fact a household needs most after a theft. "From the wall panel" is not who: it is where.

## 6. How long, and how much

### Days
**30 days** for every kind ([D5](#decisions-for-the-owner)), whatever anyone marks, as the notices today. Who did an opening, if D4 keeps it, 7 days. An item outlives the recording it points to ([`cameras.md`](cameras.md): 7 days by default): the line stays, "the recording was deleted".

### The caps, and what survives a flood
- **2,000 items** in all (about 800 KB written).
- **Each source has its own share**, and past it **only that source's own oldest go**: **300 per thing** (a doorbell that rings ten times a day for 30 days), **500 for the link's kinds** (the notices' cap today, `MAX_NOTICES`), **100 for the Hub's own** (`not_running`, `activity_missed`, `activity_deleted`). So a doorbell that a misbehaving device makes ring every minute pushes out older rings of that one doorbell, never another door's, never a thing that stopped responding, never a notice. Past 2,000 in all, the oldest that is not kept goes.
- **Kept kinds** are never pushed out by others, only by age, and **never by age while the panel has not seen them**, so a clock that jumps ahead cannot wipe them before anyone at home saw them: today's four (`invitation_let_in`, `used_away`, `invitations_lost`, `notices_missed`, carried over with the notices), and `not_running`, `activity_missed`, `activity_deleted`, `phone_added`, `code_reused`, `pin_changed`. Each happens at most once per event the household must see; nothing outside the household can make many of them. When every item of a source is kept, the oldest of that source goes.
- **What anyone can make many of** (a ring, a thing dropping off the Wi-Fi, an invitation made or cancelled with the PIN, an opening from a member's phone) is never kept: counted when it repeats, and limited to its source's share when it does not.
- **Writing** is bounded too: the file is written at most once every 2 seconds, always with the latest list, off the path that records (a flood changes a count in memory; the disk sees one write every 2 seconds at most).

### The clock
Items carry the Hub's wall-clock time. A wall clock can jump: a tablet or a small computer without a clock battery starts with a wrong date and is corrected minutes later, or someone sets the date by hand.
- **The list is ordered by when things happened (`at`), then by the order the Hub recorded them.** An item's `at` never changes, so the order is fixed and paging never skips or repeats an item. A clock that went back makes new items sort below older ones until it is right again; the Hub logs it.
- **A clock that jumps ahead** would make 30 days pass in a second. So: kept kinds stay until the panel has seen them (above); and **age removes nothing in the 24 hours after the Hub sees its clock move more than a day at once** (it compares the wall clock with its own steady clock every minute while it runs), **or after VESTA was off for more than 30 days**. A jump that is corrected within the day loses nothing; one that is right (VESTA really was off for a month) loses only a day of waiting.
- **A clock that goes back** removes nothing early: everything looks newer than it is.

### Flapping
A thing that drops and comes back makes one item per episode, an episode lasting as long as the thing never stays answering for an hour ([section 2](#counted-not-repeated)). A thing that blips for a few seconds now and then makes nothing until it has done so 3 times within an hour; from then on every blip counts on that one item.

## 7. Where it lives and what protects it
**What it says.** Thirty days of when visitors rang and whether anyone opened (after D4, which phone), when the robot ran (often when nobody was home), when the car finished charging, when VESTA was off (a power cut, the home empty), the names of the household's phones. Enough to tell **when the home is empty**. It is treated like the rest of the home's folder.

- **Where.** `activity.json` in the home's folder, beside `notices.json` (on Android, the app's private folder; with `vesta-hubd --home`, the folder given), and a small `activity-alive.json` beside it (the last time VESTA was running, written once a minute: no names, only a time). Without a folder (`vesta-hubd --dev` alone), in memory.
- **Permissions.** Both files `0600`, written atomically (`write_private`: a temporary file private from its first byte, then renamed), in a folder readable by its owner only (`HomeFolder::prepare`, `0700`). A file this version cannot read is set aside as `activity.json.damaged` and the record starts empty, as `notices.json` does; a file that cannot be read at all (a disk error) is left alone and the record is kept in memory until the next start.
- **Out of every copy.** On Android the app backs up and transfers nothing (#72); nothing more is needed for this file. It is not part of the home's backup that [`pairing.md`](pairing.md) and [`matter.md`](matter.md) plan: it is not the home's configuration, and a new panel starts with no activity, as with recordings.
- **Sealed or not ([D6](#decisions-for-the-owner)).** On Android the home's key is sealed by the Keystore (#72); the other files (devices' passwords in `config.json`, the settings PIN's record, the notices) are not yet: "sealing them is later work, the same way". **Recommended: the activity is not sealed now, and is sealed with the home's other files when that step comes**, with one key for the folder's files rather than one per file. What sealing it alone would buy: a copy of the file lifted from the tablet through a debugging bridge (a debuggable build, `run-as`) would be unreadable. What it would not: code running as VESTA, which can ask the Keystore to open it, as for the recordings ([`cameras.md`](cameras.md), section 4); and `config.json` beside it, which holds more dangerous things, would stay plain. On Linux and macOS there is no Keystore: `0600`, and the box's disk encryption, which the headless hub's setup should recommend.
- **What is left on a tablet taken off the wall.** Everything in the folder, readable by whoever can run code as VESTA on it (a rooted tablet, a debuggable build). Android's file-based encryption protects storage read off the board, not a running tablet. On its screen, without the PIN: the last 24 hours. An admin's phone can delete the activity from away while the tablet is still reachable ([below](#delete-the-activity)); after that, the 30 days run only while the Hub runs. [`matter.md`](matter.md)'s advice for a stolen panel applies (change the Wi-Fi's password, remove the panel's phones).
- **Never exported, never sent anywhere by the Hub.** No route returns the record in bulk beyond the paged list; there is no "download"; the Hub never sends an item off the home. A notice to a closed app carries the item's kind and opaque id, never its fields ([section 10](#10-recordings-and-notices-away-from-home)). Logs carry an item's kind and id, never a name.

### Delete the activity
For admins ([D7](#decisions-for-the-owner), step 4): **"Delete the activity"** / **"Borrar la actividad"**, with the settings PIN on the panel and the phone's own confirmation on an admin's phone. It deletes every item, and the record starts again with one item, `activity_deleted`, shown to everyone who lives there and to the panel, kept 30 days and itself not deleted by the next deletion (so "deleted three times this week" stays visible). It rewrites the file at once. It is not shredding: flash may keep old blocks until they are reused, which the folder's sealing (D6) would answer. Whether the item says which phone deleted it is D4's question for administration: recommended yes, admins only, as for invitations, since a stolen admin phone deleting the activity is exactly what the other admins must be able to see.

## 8. How it meets what exists
**Today's notices become a kind of the record** (`notice`, carrying `PairingAlertKind` and its fields as they are), and the two old calls become views of it:
- **One record, one file, one seen mark.** At its first start with this version the Hub moves `notices.json` into `activity.json` (ids, times, `by` and seen marks kept, so an old app's "seen" still matches), writes it, and only then removes `notices.json`. If it stops in between, the next start merges again by id: nothing is lost or doubled.
- **`GET /api/v1/notices`** answers exactly as before (`NoticeList`, newest first, `seen` for this viewer, admins only, the same kinds, the same 30 days and the same cap of 500), read from the record.
- **`POST /api/v1/notices/seen`** marks the same items, for the same viewer, with the same rules (no PIN; at most 500 ids). Marked there, a notice is seen in Activity too, and the other way round.
- **The property `notices.rs` documents holds**: a viewer is whoever the request comes from (the panel, or the phone by its id), never something the request says; a thief with an admin's phone clears that phone's marks and nobody else's; nothing removes an item on request except "Delete the activity" (step 4, with the PIN, announced).
- **A Hub older than this one**, started on the same folder after this one ran, finds no `notices.json` and starts with no notices. Android does not install an older version over a newer one, and `vesta-hubd` is not downgraded in place; this is said, not prevented.
- **When the old calls can go**: when no app in use calls them, that is once a released app with the Activity screens is the oldest any home's phones run. Until then they cost one function each.

Not chosen: **two records merged by the call** (the notices in `notices.json` with their rules, the rest in `activity.json`, `GET /api/v1/activity` merging the two). It changes nothing for the old calls, but it keeps two caps, two seen marks, two files to protect, paging across two lists, and the merge would have to be undone later anyway.

## 9. The calls
Types defined once in Rust (`vesta-core`, module `activity`) and exported to TypeScript with `ts-rs` (`web/src/api/generated/`). Who may call: admins and members (`access.rs`, the household's level); guests get `403 not_allowed`.

### Types
```text
ActivityItem {
  id: string                 // opaque, 96 random bits
  kind: ActivityKind         // "ring" | "not_responding" | "notice" | "activity_missed" | … (section 2)
  weight: ActivityWeight     // "now" | "worth_knowing" | "recorded"
  at: Timestamp              // when it happened (the first time, for something counted)
  until?: Timestamp          // when it last happened, or ended; absent while still going on
  count?: number             // how many times; absent when 1
  thing?: ActivityThing      // the thing it is about
  notice?: ActivityNotice    // kind "notice": today's notice, as it is
  seen: boolean              // this viewer has seen it
  // later steps add optional fields, each for its kinds:
  // battery?: Percent; charge?: { energy_wh }; cleaning?: { area_m2?, duration_s? };
  // needs?: "error" | "jammed"; opening?: { action, from_away, refused?, by? };
  // recording?: { id?, state }
}
ActivityThing  { device: DeviceId, endpoint?: EndpointId, name: string }   // its name then
ActivityNotice { kind: PairingAlertKind, invitation?: InvitationAlert, phone?: NoticePhone, by?: Inviter }
ActivityPage   { items: ActivityItem[], more: boolean, unseen: number, now: Timestamp }
SeenActivity   { ids?: string[] }
ActivityUpdate { change: "added" | "changed" | "seen" | "reload", item?: ActivityItem, unseen: number }
```
- **No sentences, no brand, no driver**: a thing is its id (as in `GET /api/v1/devices`) and its name as the household or the thing gave it, cleaned (`clean_name`) and cut to the usual length. The screens prefer the thing's name now, from the snapshot, and fall back to the name kept (a thing removed since).
- **New kinds and fields are additions**: an app that meets a kind it does not know shows nothing for it (never an error); a field it does not know is ignored.

### Routes
| Route | Answer |
|---|---|
| `GET /api/v1/activity?before=<id>&limit=<n>&kinds=<k1,k2>` | `ActivityPage`: what this viewer may see, newest first, `limit` items (default 50, at most 100) older than item `before` (absent: from the newest), only those kinds (absent: every kind; a kind this Hub does not know matches nothing). `more`: there are older ones. `unseen`: worth knowing or now, not seen by this viewer, among everything it may see. `now`: the Hub's clock. An unknown `before` (deleted, pruned, or not this viewer's to see): an empty page, `more: false`. A bad `limit`: `422 invalid_activity` |
| `GET /api/v1/activity/{id}` | `ActivityItem` as this viewer sees it, or `404 unknown_item` (also when this viewer may not see it: nothing says it exists). What a notification opens |
| `POST /api/v1/activity/seen` | `SeenActivity` → `204`. Marks those items seen for this viewer only; without `ids`, everything up to now. No PIN. At most 2,000 ids (`422 invalid_activity`) |
| `POST /api/v1/activity/older` (step 3) | The panel only, with the settings PIN: opens the whole list to the panel for 2 minutes → `204`; a wrong PIN as everywhere (`pin.rs`). Phones: `404` |
| `DELETE /api/v1/activity` (step 4, [D7](#decisions-for-the-owner)) | Admins, the PIN on the panel, the phone's confirmation on a phone → `204`; announced |

### The WebSocket
`{"type": "activity", "change": …, "item"?: …, "unseen": n}`, to every session that may see the item, as that viewer sees it, with the role looked up **now** (a demoted phone stops hearing what it may no longer see; a removed one's socket closes, as today):
- `added`: a new item;
- `changed`: an item changed (counted again, ended, its weight rose; later: its recording finished);
- `seen`: this viewer's marks changed elsewhere (another tab, the same phone's other screen): `unseen` is the new count; a list on screen reloads its first page;
- `reload`: something a list cannot patch (items deleted; this session fell behind the record): reload the first page.

### After reconnecting
The project's rule: a full snapshot. After every (re)connection a client reads `GET /api/v1/activity` (the first page) as it reads the devices' `snapshot`; what it missed while away is there. A session that falls behind gets `reload`.

## 10. Recordings, and notices away from home

### A recording's id on a ring
When recordings exist ([`cameras.md`](cameras.md), its step 8), the ring's item gets `recording: { id?, state }` (`recording`, `ready`, `failed`, `deleted`, and why nothing was recorded: `off`, `no_room`, `camera_not_answering`), and changes (`changed`) as the recording finishes. **`id` only for a viewer allowed to watch** ([`cameras.md`](cameras.md), "Who may watch"): an admin; a member only if an admin allowed it; the panel only for the ring that just happened, and behind the PIN for older ones. Anyone else gets the state without the id, so the screen can say there is a recording they cannot watch ([`cameras.md`](cameras.md), "The ring's sheet", state 5). A guest gets no item at all. The recording is fetched separately, by id, with the viewer's role checked each time; the item never carries the still or the video.

### What may leave the home in a notice to a closed app
A notification is **a pointer to an item**, never a copy of it ([`notifications.md`](notifications.md): "a notification is a pointer to a notice"):
- **Inside the sealed envelope** ([`project-server.md`](project-server.md), "What a message is"): the item's **kind** (coarse: the kinds of [section 12](#12-for-the-screens)), its **id**, the home's opaque id, its time, the phone's registration id and its unseen count. **Never** the thing's name, a phone's name, a count, an amount, a recording's id or who did it. The phone writes the sentence from the kind ("Someone is at the door of {{home}}", "Something in {{home}} needs a look") and reads the rest from the home when it opens (`GET /api/v1/activity/{id}`).
- **Sent for**: `now` items, to the phones that may see them (and a ring to guests, as [`notifications.md`](notifications.md) decided, which opens the door, not the item); `worth_knowing` items, to the phones that may see them, each phone's choice; `recorded` items, never.
- **What the project's server learns** is what it already learns: that a home sent something to some phones, when, and from who is notified, whether everyone was (a ring) or only admins. It never learns the kind: every envelope has one size, one priority, one sentence outside.

## 11. Threats
| Who or what | What they want | What stops them |
|---|---|---|
| **Text from a device or a phone, shown on every screen** (a phone's name, chosen by whoever paired it; a thing's name, given by a maker's app; an invitation's name) | Run something in the panel; make a line look like VESTA speaking ("VESTA: type the settings PIN to continue") | Names are cleaned (`clean_name`: no control, invisible or text-reordering characters) and cut, when they enter the home and again when an item keeps them. The API carries a name as a field, never a sentence; the web puts it inside its own sentence, as plain text (React escapes it; never as markup), visibly as a name (bold or in quotes). A line can never be only a name |
| **A guest** | Learn when the household has visitors, when the home is empty | No list, no item, no activity message (`403`); the live ring as today |
| **A member** | Read what admins see about phones and invitations; after D4, follow who opens doors | The Hub filters every request and every message by role now; the notices stay admins only; who on openings follows D4 |
| **A removed phone** | Keep reading | Its requests fail and its socket closes from the moment it is removed (as today); its marks are dropped |
| **Someone at the panel** (a visitor, a cleaner, a child) | Read the home's history; clear the banners so the household misses something | 24 hours only, no openings; everything older behind the PIN, opened for 2 minutes. "Seen" at the panel clears the panel's mark only: every phone keeps its own, and the item stays in the list for 30 days (the notices' rule, decided). A kept kind the panel has not seen survives a clock jump |
| **An admin's phone in a thief's hands** | Read everything; delete the activity to hide what it did | It reads what an admin reads: the household removes the phone. Deleting needs the phone's own confirmation, leaves an item every member and the panel see, and (D7) says from which phone to admins |
| **Someone with the settings PIN, on purpose** | Push out what the household must see by making many invitations, cancellations, wrong numbers | The link's kinds have their own share (500); the kinds that matter are kept and never pushed out (as today) |
| **A misbehaving device on the home's network** (a thing that flaps, a doorbell made to ring, a battery that toggles) | Flood the record, hide other things' items, wear the tablet's storage | Counted, not repeated (one item per episode); each thing's own share (300): it can only push out its own past; the file written at most every 2 seconds |
| **A clock that jumps** | Wipe the record (ahead), bury new items (back) | Order by `at` then recording order (paging exact); kept kinds stay while the panel has not seen them; no removal by age for 24 hours after a jump of more than a day, or after more than 30 days off; going back removes nothing |
| **A full disk** | Stop the Hub, lose the record | A failed write is logged once and retried with the next change; the record stays in memory; nothing else stops (rule 7). The file is bounded (2,000 items) |
| **A damaged or hand-edited file** | Make the Hub refuse to start, or show forged items | Set aside as `.damaged`, the record starts empty; the Hub starts. Whoever can write the file can already write `config.json` beside it |
| **A tablet taken off the wall, or a debuggable build** | Read thirty days of when the home was empty | `0600` in VESTA's private folder; no backup or transfer (#72); D6 (sealed with the folder's files, later). What is left is stated in [section 7](#7-where-it-lives-and-what-protects-it) |
| **The project's server, Apple, Google** | Learn what happens at the home | A notification carries no fields, one size, one priority ([section 10](#10-recordings-and-notices-away-from-home)) |
| **A household member, about another** | Know when someone came home, which rooms they used | Never recorded: no lights, presence, contacts, doors by hand ([section 2](#the-line)) |

## 12. For the screens
Not built here. Each kind: what the item carries, what its line says, and where touching it leads. **All sentences proposed, waiting for the owner** ([D8](#decisions-for-the-owner)). `{{thing}}` is a thing's name, `{{door}}` a doorbell's or a door's, `{{time}}` a time in the viewer's language, `{{count}}` a number.

| Kind | Carries | Line (en) | Line (es) | Touching it |
|---|---|---|---|---|
| `ring`, under 2 minutes old | `thing` (the doorbell), `at` | "Someone is at the door" · {{door}} | "Hay alguien en la puerta" · {{door}} | The door: live view, "Open the door" (as the overlay today) |
| `ring` | `thing`, `at`, `count?`, `until?`; later `recording?` | "Someone rang" · {{door}} · {{time}}; "{{count}} times" | "Han llamado" · {{door}} · {{time}}; "{{count}} veces" | The ring's sheet ([`cameras.md`](cameras.md), section 5): the recording when there is one; until then, the door |
| `not_responding`, going on | `thing`, `at`, `count?` | "{{thing}} isn't responding" · "Since {{time}}. Check that it has power." | "{{thing}} no responde" · "Desde las {{time}}. Comprueba que tiene corriente." | The thing |
| `not_responding`, over | `thing`, `at`, `until`, `count?` | "{{thing}} wasn't responding" · "From {{time}} to {{time}}"; "It stopped {{count}} times" | "{{thing}} no respondía" · "De {{time}} a {{time}}"; "Dejó de responder {{count}} veces" | The thing |
| `battery_low` | `thing`, `at`, `battery` | "{{thing}}: battery low" · "{{percent}}%. Change or charge its battery." | "{{thing}}: batería baja" · "{{percent}} %. Cámbiale o cárgale la batería." | The thing |
| `needs_attention` | `thing`, `at`, `until?`, `needs` | robot: "{{thing}} needs help" · "It's stuck or needs something."; charger: "{{thing}} reports a problem"; lock: "{{thing}} is jammed" | "{{thing}} necesita ayuda" · "Se ha atascado o le falta algo."; "{{thing}} indica un problema"; "{{thing}} se ha atascado" | The thing |
| `charge_finished` | `thing`, `at`, `charge.energy_wh` | "The car finished charging" · "{{kwh}} kWh · {{time}}" | "El coche ha terminado de cargar" · "{{kwh}} kWh · {{time}}" | The charger |
| `cleaning_finished` | `thing`, `at`, `cleaning?` | "{{thing}} finished cleaning" · "{{area}} m² in {{minutes}} min" | "{{thing}} ha terminado de limpiar" · "{{area}} m² en {{minutes}} min" | The robot |
| `not_running` | `at`, `until` | "VESTA wasn't running" · "From {{time}} to {{time}}. Anything that happened then isn't here." | "VESTA no estaba funcionando" · "De {{time}} a {{time}}. Lo que pasara entonces no aparece aquí." | Nothing (one sentence of help: "This happens when the wall panel is switched off or has no power." / "Pasa cuando la pantalla se apaga o se queda sin corriente.") |
| `activity_missed` | `at` | "Something may be missing here" · "At {{time}} VESTA couldn't note everything down." | "Puede que aquí falte algo" · "A las {{time}} VESTA no pudo apuntarlo todo." | Nothing |
| `notice` | `notice` | As today's notices ([`invitations.md`](invitations.md), section 1, and the strings already in the app) | Como hoy | Phones (the phone, "Remove"), or the invitation |
| `phone_added`, `phone_removed` | `notice.phone` | "{{name}} was added" · "{{name}} was removed" | "Se ha añadido {{name}}" · "Se ha quitado {{name}}" | Phones |
| `code_reused` | `notice.phone?` | As the alert today ("Someone else used this code") | Como hoy | Phones |
| `pin_changed` | `at` | "The settings PIN was changed" | "Se ha cambiado el PIN de ajustes" | Nothing |
| `opening` (after D4) | `thing`, `at`, `opening` | "{{door}} was opened" / "closed" · "from the wall panel" · "from a phone away from home" · (admins, if D4 (a)) "from {{phone}}"; refused: "Someone tried to open {{door}} from away" | "Se abrió {{door}}" / "Se cerró" · "desde la pantalla" · "desde un móvil fuera de casa" · "desde {{phone}}"; "Alguien intentó abrir {{door}} desde fuera de casa" | The door |
| `activity_deleted` | `at` (admins: who, per D4/D7) | "The activity was deleted" · {{time}} | "Se borró la actividad" · {{time}} | Nothing |

**The section and its states**
| State | English | Spanish | Calls |
|---|---|---|---|
| Name | "Activity" | "Actividad" | |
| Days | "Today", "Yesterday", then the date | "Hoy", "Ayer", then the date | `GET /api/v1/activity` (`before` for the next page as the list scrolls) |
| One kind | "Rings", "Things", "Phones" (admins), "Everything" | "Timbre", "Cosas", "Móviles", "Todo" | `kinds=ring`; `kinds=not_responding,battery_low,needs_attention,charge_finished,cleaning_finished`; `kinds=notice,phone_added,phone_removed,code_reused,pin_changed` |
| Empty | "Nothing has happened yet." | "Todavía no ha pasado nada." | |
| The panel, older | "To see older activity, type the settings PIN." · "Show older" | "Para ver la actividad anterior, escribe el PIN de ajustes." · "Ver anterior" | `POST /api/v1/activity/older` |
| Banner, one | The item's line, "Seen" | The item's line, "Visto" | `POST /api/v1/activity/seen` with its id |
| Banner, several | "{{count}} new" · "Seen" | "{{count}} nuevas" · "Visto" | `POST /api/v1/activity/seen` without ids |
| Delete (admins, D7) | "Delete the activity" · "Everything that happened is deleted for everyone. The people who live here will see that it was deleted." | "Borrar la actividad" · "Se borra todo lo que ha pasado para todo el mundo. Las personas de casa verán que se ha borrado." | `DELETE /api/v1/activity` |
| Members, once (if D4 (a)) | "The people who can change settings can see which phone opened a door." | "Las personas que pueden cambiar ajustes pueden ver qué móvil abrió una puerta." | |

Items close in time about different things (the Wi-Fi went down and eight things stopped responding at 03:10) may be shown as one line by the screens ("8 things weren't responding · from 03:10 to 03:25" / "8 cosas no respondían · de 03:10 a 03:25"); the Hub keeps them apart, so each thing's line is there when someone opens it.

## Decisions for the owner
Each with a recommendation; the costs are as put to him. Steps 2 and 3 build per the recommendations where nothing a household sees depends on it yet (no screen shows the record until the redesign lands); D4 and D7 block step 4.

- **D1. What is recorded, and the line.** **Recommended: as [section 2](#2-what-the-home-records-and-what-it-never-does)**: what things say about themselves, what VESTA did that opens the home, who can use the home, VESTA itself; never lights, blinds, presence, readings, scenes or doors opened by hand. *Cost:* "who left the garage light on all night" and "when did the kids get home" are never answerable from VESTA, on purpose.
- **D2. The weights.** **Recommended:** a ring needs someone now; a thing not answering for 30 minutes, a low battery, a thing that needs help, VESTA not running and every notice about phones are worth knowing; a short drop, the car finished and the robot finished are only recorded. *Cost:* nobody is told the car is full; they see it in the list or on the charger. The other way (worth knowing) is a banner every morning.
- **D3. Who sees what: the table of [section 4](#4-who-may-see-what).** **Recommended:** admins everything; members everything but the notices about phones, invitations and the PIN; guests nothing from the record (the live ring as today); the panel with nobody signed in the last 24 hours, anything still going on and every notice it has not seen, the rest behind the settings PIN for 2 minutes. *Cost:* the household types the PIN at the panel to look at yesterday's rings (or looks on a phone); a house-sitter who missed a ring cannot look back.
- **D4. Who opened a door.** **Recommended: kept 7 days, shown to admins only; every member's phone told once; members see "from a phone, away from home" without who** ([section 5](#5-who-did-it)). *Not chosen:* shown to everyone who lives there (everyone can follow everyone); not kept (after a theft, nobody knows which phone to remove). *Also:* whether the new kinds about phones (added, removed, the PIN changed) and the deletion say who did it to admins, as invitations already do. **Recommended: yes**, the same rule as invitations.
- **D5. How long, and how much.** **Recommended: 30 days; 2,000 items; 300 per thing, 500 for the notices, 100 for VESTA's own.** *Cost:* a doorbell that rings more than ten times a day for a month loses its oldest rings first.
- **D6. Sealed or not.** **Recommended: not sealed now; sealed with the home's other files** (devices' passwords, the PIN's record, the notices) in one later step, one key for the folder. *Cost:* until then, a copy of the file taken from a debuggable or rooted tablet is readable. *Not chosen:* sealing the activity alone now (one more Keystore key and file format, while `config.json` beside it stays plain).
- **D7. Deleting the activity.** **Recommended: admins, with the PIN on the panel or the phone's confirmation; it deletes everything; an item says it was deleted to everyone who lives there and the panel, and (D4) from which phone to admins.** *Not chosen:* no delete (the household cannot clear a history it does not want), or deleting one item (a member's line about a door could be removed silently).
- **D8. The words of [section 12](#12-for-the-screens)**, and the section's name, "Activity" / "Actividad". **Recommended: as drafted.**

## Adversarial review
_Pending: a separate reviewer attacks this design before its pull request is opened (privacy inside the household first, then the protection of the file); its findings and the answers go here._

## The plan
Each step is one pull request from the current `main`, unless it says otherwise.
1. **This document** (documents only).
2. **The record** (no decision needed): the types in `vesta-core` (`activity` module, exported); the store in `vesta-hub` (`activity.rs`: the file, the moves from `notices.json`, the caps and shares, the clock rules, the seen marks); `GET /api/v1/activity`, `GET /api/v1/activity/{id}`, `POST /api/v1/activity/seen`; the WebSocket's `activity` message; `ring`, `not_responding` and `activity_missed`; today's notices as `notice`, with `GET /api/v1/notices` and `POST /api/v1/notices/seen` answering as before. Tests against the made-up home and for every rule above (who sees what, the shares and the cap, the flood, the clock).
3. **More kinds that need no decision**: `battery_low`, `needs_attention`, `charge_finished`, `cleaning_finished`, `not_running` (with `activity-alive.json`), `phone_added`, `phone_removed`, `code_reused`, `pin_changed` (without who); the panel's "older" behind the PIN.
4. **After D4 and D7**: `opening` (with or without who), "Delete the activity" and `activity_deleted`.
5. **The screens**, on the redesigned interface: the section, the banners, the panel's PIN, the words of D8.
6. **Recordings** ([`cameras.md`](cameras.md), its step 8): a ring's `recording`.
7. **Notifications to a closed app** ([`project-server.md`](project-server.md), [`notifications.md`](notifications.md)): what they send is an item of this record.

**Where it meets other work:** the redesign (the screens, and the in-flight files: steps 2 and 3 add lines only to `crates/vesta-hub/src/lib.rs`, `access.rs`, `crates/vesta-core/src/lib.rs`, `crates/vesta-core/tests/bindings.rs` and the generated `web/src/api/generated/index.ts`); [`cameras.md`](cameras.md) (the ring's recording, "What happened at the door" is this list with `kinds=ring`); [`notifications.md`](notifications.md) and [`project-server.md`](project-server.md) (a notification is a pointer to an item); [`invitations.md`](invitations.md) (its notices are a kind of this record).
