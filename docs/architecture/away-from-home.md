# Reaching the home away from home

Status: **design, revised after an adversarial review; the owner's decisions taken on 2026-11-30 ([Decisions](#decisions-taken-by-the-owner-2026-11-30)), three of them against the recommendation. Built so far:**
- **The gate and the separate pools** (the plan's first pull request, `pairing.md`, "Implementation status").
- **The rest is being built in the order of section 9:**
  - the home reachable away;
  - the phone's side;
  - the switch and the words.

Reaching the home away from home is the roadmap's v1.1, first line. This document says what to build and why, what it changes for an attacker, how it is tested, and the order of the pull requests. Statements about iroh carry where they were verified: [Sources](#sources-what-was-verified-and-where).

## Why now
The phone's app has joined and used a home on a real iPhone. Taken off the home's Wi-Fi, that iPhone could not find the home. That is v1 working as designed: both endpoints use `RelayMode::Disabled` with no address lookup, the phone only dials home-network addresses (`client.rs`, `connect_within`), and the home refuses anything that does not arrive over IP before the handshake (`host.rs`, `accept_loop`). It is also the first thing a household tries.

## What is already decided
Not reopened here; the design is built on it.
- **`AGENTS.md`, "Connectivity" and rule 8.** iroh NAT traversal with a relay as plan B, never the normal path. n0's public relays by default, with a self-hosted relay configurable. Relays only ever see encrypted traffic. No accounts, no port forwarding, nothing a household has to set up. Pairing only on the home network, never over a relay. Nothing outside the home may be needed for the home to work at home.
- **[`pairing.md`](pairing.md):**
  - the v1.1 lines (Transport, "Away from home (v1.1)");
  - the threat model's rows for relay operators and for anyone on the internet;
  - Planned hardening: hold lookups back on networks that are clearly not home, and a self-hosted relay setting;
  - clients never publish;
  - a client endpoint per home, so a relay cannot link homes that share a phone.

## The design in one paragraph
Nothing is published. From its first start, the home holds one connection to a relay, unless an admin has switched "Use it away from home" off. That connection belongs to a second endpoint used only from away; the endpoint phones use at home stays exactly as it is today. Each phone learns the home's relays from the home over the link while it is at home, and keeps them next to the addresses it already caches. The list is a value a payload can carry too, so an invitation can hand it over later (designed separately). Away, a phone dials the home's key through that relay. iroh then tries to punch a direct path, and the relay carries the traffic only when that fails. Before any handshake, the home drops whatever comes through a relay from a key that is not one of its current phones. Strangers never reach a handshake, and can never take the room the home network's own connections need. What iroh's QUIC layer still answers by itself, before VESTA sees anything, is stated plainly: someone with the home's key can tell whether it is online ([section 3](#3-what-changes-for-an-attacker)). Pairing stays impossible from outside on every path. At home nothing changes: the phone tries the home network first and contacts no relay while the home answers there.

## 1. How a phone that is away finds its home

A phone already has the home's key (its `EndpointId`). To dial it from elsewhere it also needs a way in. One way is an address it can reach: a home behind its router, and certainly one behind carrier-grade NAT, has no such address until hole punching makes one. The other is the URL of the relay the home is connected to. A relay forwards a packet only to an endpoint connected to it at that moment, and silently drops packets for anyone else. An endpoint keeps exactly one such "home relay": iroh picks the nearest one in its list by measured latency and moves only when another is at least a third faster or the current one stops answering. So the question is how the phone learns which relay the home is on, now.

### (a) A relay-only record through n0's DNS/pkarr service (the line in `pairing.md` today)
**What iroh does:**
- The home adds `PkarrPublisher::n0_dns()`. iroh then signs a record with the home's own secret key and sends it by HTTPS `PUT` to `https://dns.iroh.link/pkarr`, again whenever its relay changes and every 5 minutes anyway.
- The record holds `relay=<url>` and, by default (`AddrFilter::relay_only`), no IP address.
- A phone reads it by HTTPS from the same service (`PkarrResolver`), or with an ordinary DNS query for the TXT record `_iroh.<the home's key in z-base-32>.dns.iroh.link` (`DnsAddressLookup`).
- n0's service does not use the Mainline DHT.

| Who | Learns |
|---|---|
| n0's DNS service | The home's key, its relay, and its public IP address on every publish (every 5 minutes, for as long as the home runs). Every lookup: which home's key, from which phone address, when |
| Anyone who knows the home's key | The record is public. Its relay, and the time of the last publish (a pkarr record is timestamped): whether the home was online a few minutes ago |
| The phone's network (mobile carrier, a café's Wi-Fi) | With the DNS lookup: the home's key, in clear text, in the query name. With the HTTPS lookup: only that the phone talks to `dns.iroh.link` |
| The relay | As in (b) |

- **The home's relay changes while the phone is away:** handled. The record changes within seconds, and the next lookup finds it.
- **Self-hosted:** a relay **and** an `iroh-dns-server`. That means a DNS zone delegated to it and HTTPS, two services for a household to run.
- **If n0 stops the service:** lookups fail. A phone that has not kept the relay it last found cannot reach the home. So (a) needs (b)'s cache anyway, and adds the service on top.

### (b) Publish nothing: the phone learns the home's relay at home
**What it is:**
- The home tells its phones the relay it is on, and its whole list of relays.
- It does so in the pairing answer, right after each connection, and at once whenever that changes, to every phone connected at that moment.
- The phone keeps both in `homes.json`, next to the cached addresses.
- Away, it dials `EndpointAddr { home's key, Relay(url) }`. iroh's `connect` takes a relay URL as an address with no lookup service configured.

| Who | Learns |
|---|---|
| The relay operator | The home's key and public IP address, all the time (its connection is held). For each phone that dials through it: the phone's key for this home, its public IP address and the length of the connection (iroh keeps the relay path open beside a direct one), and how much it sends until a direct path takes over |
| Anyone who knows the home's key (it is in every code the panel shows) | Whether the home is online, and, once the home has answered them, when it goes off: iroh's QUIC layer answers two kinds of malformed packet before VESTA's gate sees anything ([section 3](#what-the-gate-cannot-stop-yet)). No handshake, and nothing about the home's addresses |
| The phone's network, and the home's | A TLS connection to the relay's host name (its name is in the clear in TLS), and the DNS query for that name: "this device uses an iroh relay", not which home. On a direct path: the other end's public IP address. QUIC's first packets can be read by anyone on the way, and they carry the protocol name `vesta/api/1`, so the app can be recognised (a later hardening could choose a name that says nothing) |

- **The home's relay changes while the phone is away** (a relay down for long, or n0 moving a relay to a new URL; n0 says wire-breaking relay changes get new URLs):
  - Phones connected at that moment are told at once.
  - A phone that was not connected tries its last relay first, then the others in the home's list, each in its own attempt. With n0's four relays it finds the home on its next attempt.
  - With a self-hosted relay that the household moves, a phone away stays cut off until it next connects at home, or through another relay still in the list.
- **Self-hosted:** a relay only (a host with a public address and a DNS name; iroh's relay gets its own certificate by ACME).
- **If n0 stops its relays:** nothing reaches a home away from home, as in (a). At home nothing changes.

### (c) What else iroh 1.5 offers
- **`MemoryLookup`**: application-supplied addressing. It is a way to feed (b) to the endpoint, not an alternative to it.
- **Publishing IP addresses** (`AddrFilter::unfiltered`): puts the home's public address in a public record, and is useless behind carrier-grade NAT. No.
- **The Mainline DHT** (`iroh-mainline-address-lookup`, a separate crate not in `Cargo.lock`): no single operator, but the record is public to anyone, and DHT nodes see the home's address when it publishes. Worse than (a).
- **A record only phones can find**: published under a key derived from the lookup secret, as the home's multicast DNS name is. iroh does not offer this: its publisher signs with the endpoint's own key, and the record's name is that key. It would mean signing pkarr packets ourselves (`iroh-dns`). Every phone that knows the secret could then sign too, removed ones included, and point the others at nothing. Not now.
- **n0's authenticated relays (Iroh Services):** access by token. A token shipped in an open-source app is not a secret. That is for a project-run relay to weigh ([decision 5](#decisions-taken-by-the-owner-2026-11-30)), not a way to find the home.

**What hiding buys, honestly.** n0 runs four public relays, so someone who has the home's key can try all four whether or not anything is published. Publishing nothing does not hide a home from someone who already has its key. What it removes is:
- a second service;
- a public, signed, timestamped record of when the home was last online;
- a log at n0 of when each phone looked its home up and from where;
- the home's key in clear text in DNS queries on whatever network a phone visits.

With a self-hosted relay, it hides the home as well.

**Decided: (b)** (the owner, 2026-11-30, as recommended). It costs one message on the link and a few bytes in `homes.json`. Every phone added after the change learns the relays when it joins (pairing is always at home). Phones added before the change learn them the next time they connect at home.

**The relay list also travels in a payload.** The owner asked about inviting someone who is not at home. That collides with "pairing stays home-only" and is designed separately. What it asks of this design: whatever a phone needs to reach the home from away must be something a payload can carry, not only something learned over the link. So the list has a compact binary form next to its JSON one:
- `count (1 byte) ‖ for each relay: length (1 byte) ‖ host[:port]`, `https://` implied;
- strict decoding: at most 6 relays, no empty or unknown entries, nothing left over, and (since invitations, `invitations.md`) no relay inside a network: the rule of a list a phone receives from its home, so a link can never send a phone into the network it is on.

An invitation's payload can embed it unchanged. Nothing here loosens pairing: the QR code still carries home-network addresses only, and the pull requests of this plan keep pairing home-only.

### The home's second endpoint, for away
The home keeps the endpoint it has today, unchanged: `RelayMode::Disabled`, the port it remembers (`link.json`), and the address in the QR code and in the home's multicast DNS name. For use from away it runs **a second endpoint** with the same key:
- **The relays:** `RelayMode::Custom` with the configured list. The default list lives in one place (`away::default_relays`): n0's four production relays today, with room for the project's own relay in front of them, if one is chosen for a release (decision 5). A household's own relay replaces the list rather than adding to it.
- **Its own port:** any free one, on every interface. QUIC address discovery with the relays maps *this* port on the router or the carrier's NAT, never the home endpoint's.
- **Use only, never pairing:** it accepts `vesta/api/1` alone. `vesta/pair/1` is not one of its protocols, so the TLS handshake refuses a pairing there before the hook is even asked: pairing stays home-only by construction, on top of the hook's address check.
- **The same gate and pools:** both endpoints share one gate, one copy of the phones' keys and one set of pools.
- **Switching it off and on** starts or stops this endpoint alone. Connections at home are not touched, and nothing about the home network changes.
- **A relay only finds one endpoint per key:** the home's key is connected to a relay from this endpoint only, so a phone dialling through the relay always reaches it.
- **Nothing is published or resolved:** no address lookup service (`clear_address_lookup`), so the home publishes nothing and resolves nothing.
- **DNS:**
  - The relays' host names are resolved by the system's resolver only.
  - iroh's DNS resolver falls back by default to Cloudflare, Google and Quad9 when every system resolver fails (`FallbackMode::Deferred`). The link sets `FallbackMode::Never`.
- **Probes:** iroh's network report sends HTTPS latency probes and a captive-portal check (`/generate_204`) to the relays in the list, and learns its public address from them (QUIC address discovery, UDP port 7842). It talks to the relays in its list and to no one else, so the defaults stay.
- **No port mapping:** iroh's port mapper (UPnP, NAT-PMP, PCP) is not compiled in (`default-features = false`) and stays out. It would open a port on the household's router by itself. Behind carrier-grade NAT it would only map the router's own outer address, which is itself behind the carrier's NAT, unless the carrier offers PCP. That is listed as a later option, not part of this design.
- **No waiting for the relay:** the home never waits for the relay to start. `bind` returns before a relay is chosen, and the link never calls `Endpoint::online`. A home with no internet starts and serves its phones at home as it does now: the home endpoint has no relay at all, and the second endpoint retries in the background (checked: [section 4](#4-the-homes-side)).
- **Pairing stays relay-free:** the phone's pairing endpoint keeps `RelayMode::Disabled`, and the QR code keeps home-network addresses only, never a relay.
- **DNS on Android:** with no public fallback, iroh's resolver must be able to read the system's DNS settings. On some Android versions it can do so only after the app has handed it the JNI context (`install_android_jni_context`). The tablet's app does that before starting the hub; without it the relays' names would not resolve there.

## 2. On by default, switched off by an admin

**Decided: on by default** (the owner, 2026-11-30, against the recommendation): "It must be on out of the box, and an admin switches it off from the panel." A new home, and a home that updates to this version, can be used from away from its first start. There is no question at the end of the first run.

**What a household now gets, from the first start, without choosing it** (the costs listed before the decision, now true of every home):
- **A connection to a relay held 24 hours a day.** The relay's operator (n0 by default) sees the home's key and public address all the time, and so when its power or internet goes.
- **What leaves the home:** the relays' host names in DNS, and iroh's network report probing the relays every 20 to 26 seconds.
- **Who can reach it:** anyone who knows the home's key can send to it through a relay. The gate lets no stranger reach a handshake ([section 3](#3-what-changes-for-an-attacker)), but they can tell whether the home is online. The key is in every code the panel has shown.
- **What it depends on:** every home runs on a service n0 describes as "suitable for development and testing" ([decision 5](#decisions-taken-by-the-owner-2026-11-30)). At home nothing depends on it.
- **`AGENTS.md`:** it meets the appliance promise. Rule 8, "secure by default", now means the gate, the pools and pairing at home only, no longer that nothing leaves the home network until someone decides.

**The household is told, once and plainly.** At the end of the first run, a sentence and where to change it, not a question:
- **en:** "Phones added to this home can use it from anywhere with internet. When a phone can't reach your home directly, its messages pass through a computer on the internet. It can't read them, but it can see when your home and your phones are online. To turn this off: Settings, Phones, Use it away from home."
- **es:** "Los móviles añadidos a esta casa pueden usarla desde cualquier sitio con internet. Cuando un móvil no puede llegar directamente a tu casa, sus mensajes pasan por un ordenador en internet. No puede leerlos, pero sí ve cuándo están conectados tu casa y tus móviles. Para desactivarlo: Ajustes, Móviles, Usar fuera de casa."

**The switch stays in Settings.** On the panel it takes the settings PIN, and from a phone it is for admins, like the other settings. It reads:
- **en:** "Use it away from home". "Phones added to this home can use it from anywhere with internet. When a phone can't reach your home directly, its messages pass through a computer on the internet. It can't read them, but it can see when your home and your phones are online."
- **es:** "Usar fuera de casa". "Los móviles añadidos a esta casa pueden usarla desde cualquier sitio con internet. Cuando un móvil no puede llegar directamente a tu casa, sus mensajes pasan por un ordenador en internet. No puede leerlos, pero sí ve cuándo están conectados tu casa y tus móviles."

From away, a phone can only make the two switches stricter (the fourth pull request's code review). Switching this one off, or letting doors open from away again, is refused there with:
- **en:** "This can only be changed at home, on the wall panel or on this phone on the home's Wi-Fi."
- **es:** "Esto solo se puede cambiar en casa, en la pantalla o en este móvil con el wifi de casa."

**Switching it:**
- **Off:** the home first tells its connected phones that it has no relay any more, then stops the second endpoint. Connections at home are untouched. Phones that were not connected keep trying the relay where the home no longer is, until they next connect at home, so that relay keeps seeing their key and address. Their attempts through a relay that has not answered for an hour back off to once every 10 minutes.
- **On again:** the second endpoint starts, and connected phones are told the relays at once.

## 3. What changes for an attacker

Before this change the home was reachable only from the home network: the router stood between it and the internet, and anything that did not arrive over IP was refused before the handshake. Now that it is on by default, anyone who knows the home's key can put packets in front of it through any relay it may be on, from the home's first start. The threat model's rows are extended in [`pairing.md`](pairing.md) ("Threat model"); this section is the reasoning behind them.

### The gate before the handshake (new, and required)
A packet that arrives through a relay carries the sender's key: the relay stamps every packet it forwards with the key that client proved it holds when it connected to the relay. iroh hands that key to the home **before** any handshake (`Incoming::remote_addr()` is `IncomingAddr::Relay { url, endpoint_id }`). The gate runs first on every `Incoming`, **before** the QUIC Retry that `accept_loop` sends today (otherwise every stranger would get a Retry back):

1. **Through a relay, a key that is not one of the home's current phones: `Incoming::ignore()`.** No handshake, no state, nothing sent. Not `refuse()`, which answers. (QUIC itself has already derived the packet's Initial keys and removed its header protection by then: cheap, and done for any packet before any gate.)
2. **Through a relay, a phone's key:** a slot of its own, from a **pool of relayed handshakes**.
3. **Through a relay, a key removed (the in-memory deny set) or whose guest time ended:** ignored as well.
   - Answering it would mean completing a handshake, and iroh registers a connection, and queues the home's address candidates to the other side (its public address and its home-network addresses), **before** the `after_handshake` hook runs.
   - Such a peer can also ask the home to probe addresses of its choosing (QUIC NAT traversal's "reach out").
   - So a removed phone away hears nothing and says it cannot reach the home. It hears "removed" when it is next on the home network, where the hook says so as today.
4. **Over IP, two pools instead of one:**
   - Senders at home-network addresses get a pool that senders elsewhere can never use. Strictly, senders whose address *looks* like the home network's: neighbours behind a carrier that numbers its customers in `10.0.0.0/8` would land in it too, once something maps the home's port (relays on; iroh's port mapper stays out).
   - Everyone else gets their own pool, with Retry and 8 per source as today.
   - This is needed because turning relays on also opens a port toward the internet. iroh learns its public address through its own socket (QUIC address discovery with the relays), which makes the router, or the carrier's NAT, map that port. With the second endpoint, that is the away endpoint's port, never the home endpoint's. Behind a NAT that filters by endpoint only (which RFC 6888 recommends for carrier NAT), or on IPv6 without a firewall, anyone who learns that address can send to the port. Both endpoints share the pools.
   - With one shared pool, eight IPv6 /64 networks could hold all 64 handshakes, stalling each for 5 s, and keep phones out at home.
5. **Anything else** (iroh's custom transports, or an address that maps to nothing, which iroh reports as an IP in its own `fd15:70a:510b::/48` range): ignored. That range must never count as the home network, although it is unique-local.
6. **The gate reads a copy of the phones' keys** kept for it, not the home's lock, so a flood does not slow the hook or the panel.

Two smaller changes to the hook, also in the first pull request:
- **Address before window state.** For `vesta/pair/1` the hook checks the address before it checks whether a window is open. Today it checks the window first, so someone reaching the port from the internet could tell when "Add a phone" is open.
- **Guests' paths.** Decided: guests may use the home from away too ([decision 3](#decisions-taken-by-the-owner-2026-11-30)), so `GuestReach::Anywhere` is the default: a guest gets in through a relay like a member, and its end time holds everywhere (the gate checks it against the clock for every relayed sender). The other answer, `GuestReach::AtHome`, costs nothing to keep and stays as an option of the link that nothing surfaces. With it, a guest's connection must be on the home network too, and the home closes it once none of its paths is on the home network any more. iroh adds and drops paths after the hook, and a guest at home receives the home's public address among the candidates. A path elsewhere next to one at home is no reason to cut: iroh tries every address it knows, and cutting then would throw guests at home off and back on in a loop (the code review found that; see below). **Not seen:** QUIC lets a client move a path to a new address (migration), iroh keeps the path's old address in view, and iroh 1.5 cannot turn migration off on the home's side. A modified phone could keep a guest's connection made at home going from away, until it ends. The same limit applies to telling a request "from away" for sensitive commands. To be raised upstream.

**What it costs the home to refuse:**
- A stranger's packet through a relay costs one set lookup and a small entry that iroh keeps for each (relay, key) pair it ever heard from and never frees. Made-up keys over weeks grow the home's memory slowly.
- All senders share one queue at the relay toward the home (512 packets in iroh's relay). Someone with many made-up keys can fill it, as far as the relay's own rate limits let them (n0 publishes no numbers: "variable"). Hole punching is coordinated over that same relay path, so this can keep phones away from the home out entirely, not only slow them. It does not touch the home network.
- A malicious relay can stamp packets with a phone's key it does not hold. That buys at most a handshake from the relayed pool, which the hook then refuses, since the TLS handshake proves the real key. It never reaches the home network's pool. It does learn the home's address candidates, as anyone completing a handshake does today (the "EndpointId" row of the threat model).

**Without the gate and the separate pools, turning relays on would let anyone with the home's key, or its public address, keep its phones out, at home too.** That is why they are the first pull request, and must be in before anything is switched on.

### What the gate cannot stop yet
iroh's QUIC layer (noq) answers two kinds of malformed packet by itself, before an `Incoming` exists and so before any gate:
- **an unknown QUIC version:** a version negotiation packet;
- **a first packet whose connection ID is shorter than 8 bytes:** a close.

A third answer needs a Retry token the home gave out over IP in the last 15 seconds: an Initial carrying such a token from another address gets an `INVALID_TOKEN` close. It tells nothing to someone who could not already reach the home over IP.

Through a relay, that tells anyone who knows the home's key that the home is online. Once the home has sent them anything, the relay also remembers it, and tells them the moment the home's connection to the relay goes (`EndpointGone`), whether from a power cut or the internet going down.

The home's key is in every code the panel shows. So anyone who once photographed a code, a removed phone, and a guest whose time is over can watch when the home is on. They learn nothing else from it: no address, no handshake.

**The fix belongs in iroh:** a filter, before QUIC, for relayed packets from senders the application does not list. It is to be raised upstream with the other items: delaying the address candidates until the hook accepts, freeing the per-key entries, and a way to turn off migration on the home's side (or an event when a path migrates). A household's own relay closes it for that home, because iroh's relay can be told which keys it carries (`AccessControl`). Until then it is a stated limit, in the threat model.

### Pairing stays impossible from outside, on every path
| Path | Why it is refused |
|---|---|
| Through a relay | A phone that is joining is unknown, so the gate ignores it before the handshake. Even without the gate, the hook requires every path to be an IP address on the home network (`from_home_network`), and a relay path is not one |
| Directly from the internet | The hook requires a home-network address. `100.64.0.0/10` (carrier-grade NAT, also used by some VPNs) does not count as one: Rust's `Ipv4Addr::is_private` covers only `10/8`, `172.16/12` and `192.168/16`, and it should stay that way |
| The code's addresses | The QR code carries home-network addresses only, never a relay or a public address |
| 0-RTT | Unchanged: the home obtains a connection only after the complete handshake, and never calls `into_0rtt`. The phone keeps no TLS tickets ([section 5](#5-the-phones-side)) |
| The away endpoint | It does not accept `vesta/pair/1` at all: the TLS handshake fails on the protocol, before the hook |
| A relayed path that later becomes direct | A pairing connection can never start relayed (first row). The hook checks the paths at the end of the handshake, and a path iroh adds later is not checked again. Only a phone that was on the home network at the handshake gets that far, and its pairing endpoint has no relay to add |
| A sender that looks like the home network | Some mobile carriers number phones in `10.0.0.0/8`. A phone on the same carrier as the home could arrive with a private address, if that carrier routes its private addresses between customers and the home's router has a port mapped toward the home (address discovery maps one). It would still need the code on the panel's screen (128 bits, rotating every 30 s, the window open). Possible in v1 only with a port forwarded by hand; recorded, not fixed |

### What else changes
- **A removed phone** keeps the home's key, the lookup secret, the relay list and the home's public address from its last direct path. Through a relay it is ignored; it can still tell whether the home is online ([above](#what-the-gate-cannot-stop-yet)). Directly, it is where anyone who knows the home's public address is: the internet pool, and a handshake the hook refuses, after iroh has sent it the home's address candidates.
- **A copied phone key** (the phone stolen unlocked, or malware with root, which is out of scope) works from anywhere until the phone is removed, no longer only on the home network. This is the largest change. Removal works at once, wherever the phone is. **Admins are told** the first time each phone uses the home from away (the fourth pull request).
- **Sensitive commands from away** (unlock; open a door, gate or garage). Decided: they work from away ([decision 4](#decisions-taken-by-the-owner-2026-11-30)), with what `AGENTS.md` demands for them anywhere: an authorized role (members and admins, never guests) and the biometric confirmation on the phone.

  **Found while building on the decision:** the phone's app had no biometric check at all. The door button asked for confirmation in a plain dialog, its comment said the biometric check happens "upstream", and nothing implemented it on Android or iOS.

  **Built since** (its own pull request, before the fourth; `apps/tauri/src-tauri/src/phone/confirm.rs`):
  - **How it works.** After the on-screen question, the page asks the app (`phone_confirm_command`). The app shows the system's prompt (Tauri's biometric plugin, called from Rust; the page has none of its commands). Only on success does the app send the command itself, `POST /api/v1/commands` with `vesta-confirmed-by: biometrics`.
    - The phone's proxy removes every `vesta-` header the page sends.
    - The home reads that header only on a phone's link (`Confirmation::PhoneBiometrics`). Anything else is a "yes" on screen (`Confirmation::OnScreen`) or nothing.
  - **It fails closed.** A cancel, a face or finger not recognised, nothing set up, a lockout, or an answer the page does not know: nothing is sent.
  - **Biometrics only** ([decision 7](#decisions-taken-by-the-owner-2026-11-30), the owner's, 2026-11-30): the phone's screen-lock code never stands in for it. One constant, `PHONE_CODE_ALLOWED`, off, offered as a setting nowhere. What each choice allows is in the next paragraph.
  - **Where there is no prompt** (the app on a computer, a browser, the wall panel), the on-screen "yes" still confirms, as before. The fourth pull request refuses that from away.
  - **It is still the app's word.** The home cannot tell whether a face or a finger was checked: a copied key, or an app built to lie, sends the same header without any prompt.

  **What each choice allows**, from the platforms' own documentation (Apple's LocalAuthentication headers in the iOS SDK; Android's `BiometricPrompt` and `BiometricManager.Authenticators` reference):

  | | Biometrics only (the default) | With the phone's code allowed |
  |---|---|---|
  | **iOS: the policy** | `deviceOwnerAuthenticationWithBiometrics`, its fallback button hidden (`localizedFallbackTitle` set to an empty string, which hides it) | `deviceOwnerAuthentication`: "Biometric or passcode authentication is required … Otherwise they are asked to enter device passcode" |
  | **iOS: after failed tries** | "Biometric authentication will get locked after 5 unsuccessful attempts. After that, users have to unlock it by entering passcode … either at Lock Screen or … by the means of LAPolicyDeviceOwnerAuthentication." Evaluation then "will fail with … LAErrorBiometryLockout". The code is never accepted for the command; the phone shows "Too many tries". (`LAErrorBiometryLockout`'s own comment adds that evaluating this policy "will ask for passcode as a prerequisite" to unlock biometry. Whether a code typed there also confirms is not documented: item 16 of the real test checks that it does not open the door) | The prompt offers "Enter Passcode" after a failure. When biometry is locked out the passcode is asked instead and confirms the command. "Passcode authentication will get locked after 6 unsuccessful attempts with progressively increased backoff delay" |
  | **iOS: no Face ID or Touch ID set up** | Fails (`LAErrorBiometryNotEnrolled`): "This phone can't confirm it's you…" | The passcode alone confirms; no passcode either: "set a screen lock" |
  | **Android: what is allowed** | `BIOMETRIC_STRONG` (Class 3) only, through a Keystore key that only that check unlocks (the plugin's `biometric_cipher`); no "use PIN" button. A phone with only a weak (Class 2) face unlock cannot confirm | `BIOMETRIC_WEAK \| DEVICE_CREDENTIAL`: any enrolled face or fingerprint, or the PIN, pattern or password ("Lets the user authenticate using either … biometric or their lock screen credential") |
  | **Android: after failed tries** | `ERROR_LOCKOUT`: "This occurs after 5 failed attempts, and lasts for 30 seconds." Then `ERROR_LOCKOUT_PERMANENT`: "Biometric authentication is disabled until the user unlocks with their device credential (i.e. PIN, pattern, or password)", on the lock screen. The prompt itself never takes the PIN (`DEVICE_CREDENTIAL` is not among the allowed authenticators) | The prompt offers the PIN, pattern or password, and it confirms the command |
  | **Android: no face or fingerprint set up** | Fails: "This phone can't confirm it's you…" | The PIN, pattern or password alone confirms; no screen lock: "set a screen lock" |

  The reason for the default: the commonest theft is someone who watched the code being typed and then took the phone. With the code allowed, that person opens the home's doors from anywhere at once.

  **What biometrics only does not stop yet** (found by the code review): the same person can use the code to **add a face or finger of their own** in the phone's settings, which then passes the prompt.
  - On Android, adding a fingerprint or face makes the plugin's Keystore key invalid, but the plugin quietly makes a new one when it next encrypts.
  - On iOS nothing compares the faces and fingers set up.
  - The phones' own protections stop this only when they are on: iOS's Stolen Device Protection and Android's Identity Check ask for the face or finger itself, not the code, before biometrics can be changed away from familiar places.

  So biometrics only makes the thief's work longer and leaves a trace (a new face or finger on the phone), but does not by itself keep them out.

  **The fix: the check tied to the faces and fingers set up at joining** (the pull request after the fourth). The coordinator's brief, 2026-11-30: a key made at joining on Android, invalidated by a new enrolment and never made again; the biometry state kept at joining on iOS and compared on each check; the joining screen's words; what happens to phones that joined before; and how the person gets back after adding a finger of their own, without an admin adding the phone again.
  - **What the phone keeps, for each home** (a member's or an admin's phone; guests have no sensitive commands), in the app's own folder next to its keys:
    - **Android:** a key of its own in the Android Keystore: AES-256-GCM, usable only right after a strong (Class 3) face or fingerprint check, once per use, and invalidated by Android when a face or finger is added. `KeyGenParameterSpec.Builder.setInvalidatedByBiometricEnrollment`, on by default for such a key: such keys "are *irreversibly invalidated* when a new biometric is enrolled, or when all existing biometrics are deleted", which "improves security by ensuring that an unauthorized person who obtains the password can't gain the use of biometric-authenticated keys by enrolling their own biometric. However, invalidating keys makes key-dependent operations impossible, requiring some fallback procedure to authenticate the user and set up a new key" (the Android 37 sources). With it, 32 random bytes sealed at joining. The app's own Kotlin (the phone plugin), not Tauri's biometric plugin: that one keeps a single key for the whole app and quietly makes a new one when it is invalidated.
    - **iOS:** what LocalAuthentication reports about the faces and fingers set up, read from the same check that confirmed it was the person: `domainState.biometry.stateHash` (iOS 18 and later) and `evaluatedPolicyDomainState` (older, still answered), both kept when both are there. Apple's headers (iOS SDK 27.2, `LADomainState.h`, `LAContext.h`): "If biometric database was modified (fingers, faces were removed or added), `stateHash` data will change", with a warning: "the value returned by this property can change exceptionally between major OS versions even if the state of biometry has not changed". The app's own Swift (the panel plugin), not Tauri's plugin, which cannot read it.
  - **At joining:** on the home's first screen after the phone joined (still at home: pairing is home-only), "One more step: confirm it's you" asks the person to confirm with the system's prompt, and the phone keeps the result. "Not now", cancelled, or no face or fingerprint set up: the phone has joined all the same, and is "not tied yet" (below). The tie needs the home on screen, so it is not part of the "<home> is ready" screen itself.
  - **On each check before a sensitive command:**
    - **Android:** the home's key unlocks through the prompt and must open the sealed bytes. A key invalidated by a new face or finger, a key missing, or bytes it cannot open: **changed**. The key is only ever made at a tie, never on a check.
    - **iOS:** the prompt, then the state from the same check compared with the one kept. Different: **changed**.
    - **Changed** sends nothing, at home and away, and says why, before any prompt (Android: the key refuses to start; iOS: the state, read without a prompt, then again from the check). On Android any other way the key cannot be used (some phones' updates break keys) counts as changed too, so the PIN recovers it.
  - **Phones that joined before this version** (and phones that skipped the prompt at joining, and a phone let in by invitation, `invitations.md`, which joins away from home) are **not tied yet**. They keep everything else: the home, the lights, the scenes, the settings of an admin. Only sensitive commands wait: from them the phone asks to "confirm it's you once, at home". At home (the home's own endpoint, which takes phones only on the home network since the fourth pull request), the same prompt as at joining ties it. **No PIN for this first tie:** such a phone is where every phone was before this version, and the home cannot tell an honest phone from one whose thief already added a face; asking all of them for the PIN would stop every household member at the first door after the update.
  - **After a face or finger changed** (added on Android, or all removed; added or removed on iOS, including "Reset Face ID"; and on iOS, exceptionally, after a major update with nothing changed, as Apple warns), the person gets back **at home, with the settings PIN**, on the phone itself: the PIN first, typed by anyone who knows it, then the prompt, which makes a new tie. No admin adds the phone again, and the phone keeps its place in the home. Why the PIN: a new face or finger is exactly what a thief who knows the phone's code does, and being at home is not enough on its own, since the home's Wi-Fi reaches the street. It is the bar a phone of someone who lives here already needs to be added (presence and the PIN). **Admins are told** each time the PIN is typed for it ("The settings PIN was typed on {{name}} so it can open doors again"), and each time a wrong one is ("A wrong settings PIN was typed on {{name}}"). **Each phone gets three wrong PINs a day here**, fewer than the household's five free ones: a member's stolen phone, in reach of the home's Wi-Fi, can neither guess for long nor lock the household out of its own PIN, which removing that phone takes (in memory: a restart of the home gives them back).
  - **Where the home checks:** `POST /api/v1/phone-check`, for a member's or an admin's phone on the home network only (`at_home_only` from away), with the settings PIN when the phone sends one; the phone sends it after a change, and asks without it first so that away from home it says "Do this at home" before asking for a PIN. The rest is the phone's own: **still the app's word**, like the prompt itself. A copied key, or an app built to lie, skips all of it.
  - **A wall panel from before this check** cannot be asked. A first tie goes ahead without it (it needs no PIN), so a newer phone app keeps opening doors there, now tied; a tie after a change waits for the panel's update ("Your home needs an update").
  - **The phone's own housekeeping:** one prompt at a time; none while the app is not on screen; on Android, the key of a tie that did not finish is forgotten, and at every start the keys no home keeps any more (a home joined again, a tie never answered) are swept.
  - **Going back to an older app** that does not know the tie writes `homes.json` back without it, which turns "changed" into "not tied yet". Android refuses an older version over a newer one unless the app's data is wiped, which removes the homes too.
  - **What it stops:** a thief who knows the phone's code and adds a face or finger of their own opens nothing from this phone, at home or away, until someone types the settings PIN at home. **What it does not:** a thief who knows the settings PIN too; a copied key (the hardware-bound confirmation below); a phone that was never tied, until its first tie (the thief could tie their own face at home); on Android, removing one fingerprint of several (only an addition invalidates the key, or removing them all).
  - **It is also most of the way to the hardware-bound confirmation below:** the Android key, made at a tie and used once per check, is the place where the home's challenge would be signed.

  **What a phone with no face or fingerprint set up says** (biometrics only): "This phone can't confirm it's you: set up face or fingerprint unlock in its settings, then open VESTA again. You can still do this from the wall panel, or with your key or remote as always." (Spanish in section 5.) On iOS the plugin reads what is set up when the app starts, hence "open VESTA again".

  **What a stolen unlocked phone can do from away, until it is removed:**
  - everything its role allows (see every device, switch everything, run scenes; an admin's phone also the settings);
  - a member's or admin's phone: open the doors, if the thief passes the phone's biometric prompt. By default the prompt does not take the passcode, but a thief who knows the passcode can add a face or finger of their own first (above: what biometrics only does not stop yet).

  **What a copied key can do from away:** the same without any prompt, since a modified app simply sends the confirmation header. Keys sit in the Keychain and the Android Keystore, which do not give them up. On Windows and Linux they are `0600` files that same-user malware can read (`pairing.md`, "Keys, platform by platform").

  **What limits it today:**
  - the role (guests have no sensitive commands);
  - removal, which takes effect at once wherever the phone is (the gate ignores it, the hook refuses it);
  - the admins' notice of a phone's first use from away;
  - an admin's switch to keep these commands for use at home ("Open doors only at home", off by default: the home refuses the command on a connection from away, that is one through its endpoint for away, since its own endpoint takes phones only on the home network; see the limit on QUIC migration above).

  **What the hardware-bound confirmation would take** (a plan, not built; `pairing.md`, Planned hardening):
  1. At pairing, at home, the phone makes a second key: P-256, in the Secure Enclave on iOS (`kSecAttrTokenIDSecureEnclave`, access control `.biometryCurrentSet`), or in StrongBox or the TEE on Android (`setUserAuthenticationRequired`, a strong biometric for every use). It registers the public half with the home.
  2. For a sensitive command, the home sends a fresh challenge (random, valid for 30 s, single use) over the link.
  3. The phone signs `challenge ‖ home id ‖ endpoint ‖ command` with that key, which the system releases only after the biometric check.
  4. The home verifies the signature (RustCrypto `p256`) before running the command.
  5. A phone without such a key (no biometrics enrolled, an older phone) gets no sensitive commands, or only at home, as the admin chooses.

  It needs: native code on both platforms (iOS has no plugin of the phone's own yet), a new step on the wire, existing phones registering a key the next time they are at home, and the system's key attestation to be trusted (to know the key really is in hardware). Several days, and an owner's decision on attestation.
- **A stolen wall tablet** (the home's secret key) can pass for the home from anywhere, not only on the home network. A relay keeps one connection per key and the newest wins (`SameEndpointIdConnected`), so the thief also pushes the real home off its relay while connected. Phones still get only data from a home, never HTML or JavaScript. The answer is the one `pairing.md` gives: the home set up again, and "Replace <home>" (v1.1).
- **A fake home** (a malicious QR sticker) can give the phone a relay of its own. That relay then sees the phone's public address whenever the fake home is the one on screen and the phone is away. The phone accepts only `https` relay URLs with a plain host name or address and no path, at most 6 of them, and dials them only for the home on screen.
- **What the home's relay connection reveals while it is held:**
  - **To the relay operator:** the home's key and public address, all the time, and so when its power or internet goes. Each phone's key for this home and its public address (a rough location). How long each of its connections lasts: iroh keeps the relay path open beside a direct one (a relay path is dropped after 30 s of silence, and iroh keeps it alive). Its traffic's timing and size while it is relayed.
  - **To the home's internet provider:** a long-lived TLS connection to a relay host name, and on direct paths the phones' public addresses.
  - **To any network on the way:** the protocol name in QUIC's first packets (`vesta/api/1`).
  - **Nothing about what is said.**
  - **The home's own records:** the home never stores or logs a phone's public address.
- **Phones away no longer knock on private addresses.** Today every attempt also sends to the home's cached home-network addresses, on whatever network the phone is on, including a carrier's `10.0.0.0/8`. A packet to the same private address and port, on every network, marks the phone. The home-network attempt now runs only on Wi-Fi or Ethernet ([section 5](#5-the-phones-side)).
- **A relay can link homes that share a phone** only by address and time: each home has its own key on the phone, and one home is active at a time. A phone that switches homes within a minute shows two keys from one address.

## 4. The home's side

**A home with no internet at all starts and works at home exactly as before.** This is checked, because the default changed:
- **`vesta-hubd` and the wall tablet's app start the link the same way** (`LinkHost::start`). The home endpoint has no relay, so it binds and serves as before.
- **The second endpoint binds without waiting for anything.** iroh's `bind` returns before a relay is chosen, and the link never waits for the relays.
- **Relays unreachable, or their names not resolving:** iroh retries in the background and logs at debug and warning level. Nothing reaches the panel's screen: `GET /api/v1/pairing` stays available, and no error is shown.
- **Tests:** a home whose relay cannot be reached (nobody listening on its port) and one whose relay's name cannot be resolved (a DNS server that never answers) both start within the time a home without relays takes. Phones pair, connect and use them at home, and their codes carry the same home-network addresses.


| Kind of home | What holds the relay connection | What is not covered |
|---|---|---|
| `vesta-hubd` (a Linux box; macOS for development) | The process. iroh pings its home relay every 15 s and reconnects by itself | A Mac that sleeps is not reachable; tests run it under `caffeinate` |
| The desktop app with the hub | The app's process, as the link today | A laptop that sleeps or closes its lid. macOS App Nap may slow a hidden window's timers, which could delay the relay's pings; to be checked, and the hub may need to ask the system not to nap |
| The Android wall tablet | The foreground service (`HomeService`), whose process keeps its network in Doze, with the partial wake lock keeping the CPU on for the 15 s pings. Measured on the emulator for phones reaching the link over unicast UDP in forced Doze (`android-hub.md`, Phones); a TCP connection to a relay is not measured | **Network changes:** iroh's documentation says Android does not tell native code about them; the panel plugin has to call `Endpoint::network_change()` from a `ConnectivityManager` callback. It does not today (this matters to following a new address on the home network as well). **Wi-Fi power save:** from Android 14 the high-performance Wi-Fi lock applies only with the screen on, so plan B may start slower at night: latency, not loss. **Makers' battery killers:** the battery question already asked. **A crash:** the hub comes back only with the panel (`android-hub.md`) |

Data and battery are not a concern on a wall. Reachability is: the real tablet must show its relay connection surviving a night in Doze ([section 8](#8-how-it-will-be-tested)).

## 5. The phone's side

**Home network first, plan B after a head start:**
- On Wi-Fi or Ethernet, each attempt starts as today: the cached home-network addresses and the code's hints, from an endpoint with no relay. At home the home answers in milliseconds, and no relay is ever contacted.
- If it has not answered within a head start (a second, tuned by the real test), the phone starts a second attempt through the home's relay, from an endpoint with relays. The first to connect wins, and the other is dropped.
- On mobile data there is no home network to try: plan B starts at once.
- Away, the person waits that second (none on mobile data) plus the time to reach the relay.
- When neither connects, the attempts back off as today (1 s doubling to 30 s), and a request waiting on screen starts one at once.

**One plan-B endpoint, only while it is needed:**
- It is made when plan B is first needed, and kept while that home is on screen and the phone is away, so moving between mobile networks does not mean a new endpoint each time.
- While it exists it holds a connection to the home's relay with the phone's key for this home, and iroh's network report runs every 20 to 26 s. So it is **closed**, not only its connection, when the phone is back on a home-network connection and when that home leaves the screen.
- It keeps no TLS session tickets (`Builder::max_tls_tickets(0)`), so nothing can ever go as 0-RTT. Until now 0-RTT was ruled out by making a new endpoint for every attempt.
- Its relay list is the home's alone: the phone's own home relay is one of the home's, and no other relay learns its key.
- Like the home's endpoint, it publishes nothing, and resolves the relay's name with the system's resolver only (`FallbackMode::Never`).

**Moving between Wi-Fi and mobile data** (the case the WebSocket reconnect exists for):
- iroh keeps each path alive with a heartbeat every 5 s and drops a silent one after 15 s. A connection that has more than one path moves to another by itself; iroh's own tests show a connection surviving a switch of network on either side.
- A home-network connection has only its home-network path, so when the Wi-Fi goes, the phone does not wait for it to die: on the system's word that the network changed, it starts a fresh attempt at once.
- On Android that word comes from the app, which forwards `ConnectivityManager`'s callbacks to `Endpoint::network_change()`, as on the tablet. On iOS, from `NWPathMonitor`, through the phone's plugin.

**Not what the phone sends: iroh's NAT traversal.** On a plan-B connection, iroh probes the addresses the home's second endpoint offers, to find a direct path; those include its home-network addresses, which is how a phone at home on plan B finds its way back. On mobile data those probes go out to private addresses that lead nowhere, and the carrier can see them. iroh 1.5 cannot filter the probes it sends; it is the fifth request upstream ([section 9](#9-the-implementation-plan)). Making plan B relay-only on mobile data would stop them, and with them every direct path on mobile data.

**Back home:** once a plan-B connection's path in use is a home-network address (or one in the phone's own IPv6 /64), the phone makes a home-network connection, then closes the plan-B one **and its endpoint**. The relay then stops hearing from it, and the home is used the way it is at home.

**Where the home answered:** the phone saves the addresses where the home answered right after connecting at home (`upstream.rs`, `client.rs` `remote_addrs`). A connection made through plan B goes to the home's second endpoint, whose port is not the home endpoint's, so its paths are never saved: a phone back home must reach the home endpoint. Instead the home tells its phones its own home-network addresses (the ones a code carries) in `LinkInfo` (`addrs`), with the relays and whenever they change, and the phone keeps the home-network ones. A phone the long way thus comes home to the right place even when the home's address changed while it was away. (Built in the third pull request; the design first said the phone would save the plan-B connection's home-network path.)

**The wait for a refusal:** after connecting, the phone waits 300 ms for a close from the home before calling the connection usable (`client.rs`). Over plan B that wait grows with the path's measured round trip. A refusal that does come over plan B (the phone already has 4 connections, or was removed at that very moment) is then told apart from a usable connection, instead of failing on the first request.

**Looking the home up on the network** (multicast DNS), now that being away is normal:
- **Never on mobile data:** the phone looks up only while the system says it is on Wi-Fi or Ethernet (Android: `NetworkCapabilities`; iOS: `NWPathMonitor`). Looking up on mobile data finds nothing anyway.
- **Not while a connection through plan B lasts:** inside it, the home tells the phone its current home-network addresses (above). A home that changed address while the phone is at home is found that way, when the home has internet.
- **Alongside plan B, not after it.** On Wi-Fi, when the cached addresses fail, the lookup runs at the same time as the plan-B attempt. A home whose internet is down and whose address has changed must be found by name at once, not after a relay attempt times out (`AGENTS.md`, rule 7).
  - As built, the lookup is part of the attempt at home: it starts once the cached addresses have failed, and is dropped when plan B connects first. Plan B usually connects first away from home, so there is often no lookup at all.
  - The cost: someone on a café's Wi-Fi may see the phone ask for the name once when it joins that Wi-Fi.
  - After that, while plan B reaches the home, there are no more lookups. While it does not, at most once a minute, as today.
- **With the switch off (an admin turned it off), as before this change but never on mobile data.** Holding lookups back on Wi-Fi networks where the home was never reached needs a network's identity: its name needs location permission on both systems, so this is not proposed.

**iOS:**
- Plan B goes to a relay on the internet, so on mobile data there is no Local Network question.
- Whether iOS asks or blocks anything when the phone dials the home's cached home-network addresses over mobile data is for the real test to show.
- A phone whose owner said no to Local Network reaches the home **at home through plan B**, if the home has internet.
  - That works, but goes against "At home: … No cloud round-trip" (`AGENTS.md`, Connectivity), for as long as the permission is off. The home still does not *need* the internet, since without it that phone cannot reach it at home at all, as today.
  - iOS has no call to read that permission. The phone can tell it roughly: it is on Wi-Fi, connected the long way, and the home's candidates include an address in the phone's own subnet that it never reaches. It then says so (table below), next to the explanation iOS needs anyway ([`pairing.md`](pairing.md), "iOS: what is still needed").
- In the background iOS suspends the app, and its connection with it. The phone reconnects when the app comes back to the screen, starting at once, not after the backoff.

**Android:**
- No permission beyond `INTERNET`.
- The multicast lock stays as today, held only while the app is on screen.
- In the background the process is cached and may be frozen. It reconnects on return, as on iOS.

### What the person sees
In the glossary's words; nothing says relay, tunnel, server or IP. The state comes from the link (typed), not from parsing anything.

| When | English | Spanish |
|---|---|---|
| Connected through plan B for more than 10 s (a quiet line under the home's name, gone when a direct path takes over) | "Reaching {{name}} the long way. It may be a little slower." | "Llegando a {{name}} por el camino largo. Puede ir algo más lento." |
| Cannot reach the home, and the home can be used away from home | "Can't reach {{name}} right now" (as now). "This phone keeps trying. Check that it has internet. If it does, the wall panel may be off, or there may be no internet at home." | "Ahora mismo no se puede conectar con {{name}}" (as now). "Este móvil lo sigue intentando. Comprueba que tiene internet. Si lo tiene, puede que la pantalla de casa esté apagada o que en casa no haya internet." |
| Cannot reach the home, and an admin has switched "Use it away from home" off (the phone knows because the home told it it has no relay) | "Can't reach {{name}} right now". "This phone keeps trying. For now, {{name}} can only be used at home, on its Wi-Fi." On an admin's phone, also: "To use {{name}} from anywhere again, turn on Use it away from home on the wall panel: Settings, Phones." | "Ahora mismo no se puede conectar con {{name}}". "Este móvil lo sigue intentando. Por ahora, {{name}} solo se puede usar en casa, con su wifi." En el móvil de un administrador, también: "Para volver a usar {{name}} desde cualquier sitio, activa Usar fuera de casa en la pantalla: Ajustes, Móviles." |
| A door, gate or garage pressed from away while an admin keeps them for use at home ("Open doors only at home", off by default) | "{{door}} can only be opened at home." | "{{door}} solo se puede abrir en casa." |
| The phone's biometric prompt before a sensitive command | "Confirm it's you to open {{door}}" (a lock or a charger: "Confirm it's you to unlock {{name}}"; its button: "Cancel") | "Confirma que eres tú para abrir {{door}}" ("Confirma que eres tú para desbloquear {{name}}"; "Cancelar") |
| The phone has no face or fingerprint set up (biometrics only) | "This phone can't confirm it's you: set up face or fingerprint unlock in its settings, then open VESTA again. You can still do this from the wall panel, or with your key or remote as always." | "Este móvil no puede confirmar que eres tú: configura el desbloqueo con la cara o la huella en sus ajustes y vuelve a abrir VESTA. Puedes hacerlo desde la pantalla, o con tu llave o mando como siempre." |
| The phone has no screen lock (either choice) | "This phone can't confirm it's you: set a screen lock in its settings, then open VESTA again. You can still do this from the wall panel, or with your key or remote as always." | "Este móvil no puede confirmar que eres tú: pon un bloqueo de pantalla en sus ajustes y vuelve a abrir VESTA. Puedes hacerlo desde la pantalla, o con tu llave o mando como siempre." |
| Too many failed tries | "Too many tries. Unlock this phone with its code, then open VESTA again and retry." | "Demasiados intentos. Desbloquea el móvil con su código, vuelve a abrir VESTA e inténtalo otra vez." |
| Face or finger not recognised | "{{door}} wasn't opened: this phone didn't recognise you. Please try again." | "{{door}} no se ha abierto: este móvil no te ha reconocido. Inténtalo de nuevo." |
| The phone could not check (Face ID turned off for VESTA; Android with only a weak face unlock) | "{{door}} wasn't opened: this phone couldn't confirm it's you. Check in the phone's settings that VESTA may use face or fingerprint unlock. You can still do this from the wall panel, or with your key or remote as always." | "{{door}} no se ha abierto: este móvil no ha podido confirmar que eres tú. Comprueba en los ajustes del móvil que VESTA puede usar el desbloqueo con la cara o la huella. Puedes hacerlo desde la pantalla, o con tu llave o mando como siempre." |
| The home does not know the phone's way of sending yet (an older home) | "{{door}} wasn't opened: your home needs an update before doors can be opened from this phone. You can still do this from the wall panel." | "{{door}} no se ha abierto: tu casa necesita una actualización para poder abrir puertas desde este móvil. Puedes hacerlo desde la pantalla." |
| The person cancelled the prompt | Nothing is shown ("{{door}} wasn't opened." is kept for quiet callers) | No se muestra nada ("{{door}} no se ha abierto.") |
| iOS, the first time Face ID is used | "VESTA uses Face ID to make sure it's you before opening or unlocking anything." | "VESTA usa Face ID para asegurarse de que eres tú antes de abrir o desbloquear algo." |
| **The check tied to the faces and fingerprints set up** (section 3). On the home's screen, right after joining, and on a phone that joined before: a member's or an admin's | "One more step: confirm it's you". "So that only you can open doors and gates from this phone, confirm it's you with your face or fingerprint. Do it at home, on its Wi-Fi." Buttons: "Confirm it's me", "Not now" | "Un paso más: confirma que eres tú". "Para que solo tú puedas abrir puertas desde este móvil, confirma que eres tú con la cara o la huella. Hazlo en casa, con su wifi." Botones: "Confirmar que soy yo", "Ahora no" |
| …its prompt | "Confirm it's you to open doors from this phone" | "Confirma que eres tú para abrir puertas desde este móvil" |
| …done | "Done: this phone checks it's you before opening doors." | "Hecho: este móvil comprueba que eres tú antes de abrir puertas." |
| …away from home | "Do this at home, on its Wi-Fi." | "Hazlo en casa, con su wifi." |
| A door pressed on a phone not tied yet | "{{door}} wasn't opened: this phone hasn't confirmed it's you yet. Do it once at home, on its Wi-Fi." | "{{door}} no se ha abierto: este móvil aún no ha confirmado que eres tú. Hazlo una vez en casa, con su wifi." |
| The faces or fingerprints changed: on the phone's home screen | "Doors stay shut from this phone". "The faces or fingerprints set up on this phone changed. To open doors from it again, confirm it's you here at home, with the settings PIN." Button: "Confirm it's me" | "Las puertas no se abren desde este móvil". "Las caras o huellas registradas en este móvil han cambiado. Para volver a abrir puertas desde él, confirma que eres tú aquí en casa, con el PIN de ajustes." Botón: "Confirmar que soy yo" |
| …a door pressed | "{{door}} wasn't opened: the faces or fingerprints set up on this phone changed. To open doors from it again, confirm it's you at home, with the settings PIN." | "{{door}} no se ha abierto: las caras o huellas registradas en este móvil han cambiado. Para volver a abrir puertas desde él, confirma que eres tú en casa, con el PIN de ajustes." |
| …the PIN pad | "Confirm it's you again". "Type the settings PIN, then confirm it's you with your face or fingerprint." | "Confirma de nuevo que eres tú". "Escribe el PIN de ajustes y después confirma que eres tú con la cara o la huella." |
| …the admins hear | "The settings PIN was typed on {{name}} so it can open doors again." | "Se ha escrito el PIN de ajustes en {{name}} para que vuelva a abrir puertas." |
| …and for a wrong PIN | "A wrong settings PIN was typed on {{name}}." | "Se ha escrito un PIN de ajustes incorrecto en {{name}}." |
| An iPhone taking the long way at home (Local Network off, as above) | Under the line above: "If you're at home, VESTA may not be allowed on your local network: Settings, VESTA, Local Network." | "Si estás en casa, puede que VESTA no tenga permiso para la red local: Ajustes, VESTA, Red local." |
| A code scanned away from home | Unchanged: "You need to be at home, on the same Wi-Fi" | Unchanged: "Tienes que estar en casa, en la misma wifi" |

"Not answering" is still said only after 20 s, counted from whichever notices first, as now.

## 6. What does not work away from home, and says so
- **Adding a phone with the code on the panel.** Pairing is accepted on the home network only, and that does not change. The phone says "You need to be at home, on the same Wi-Fi". Inviting someone who isn't here is designed separately, in [`invitations.md`](invitations.md), for the owner's decision: an admin sends an invitation that opens a door of its own, reachable only through the home's relays, and the phone that answers it is let in once an admin types the number shown on it. It proposes a change to `AGENTS.md` rule 8, and leaves this section's rule for the code as it is.
- **Video.** Not in the link today. Its open question is in `pairing.md` ("Remote video when no direct path exists") and belongs to the doorbell spike (v2). Over plan B, n0's public relays are rate-limited, so even a low-quality stream through the link would be at their mercy.
- **Finding the home by its name on the network.** Multicast DNS never leaves a network, so away the phone relies on the relay it learned.
- **A home with no internet:** nothing reaches it from away, and the phone says so in the words above. At home it keeps working, with nothing outside needed.
- **Phones that have not connected at home since the change** have no relay to dial until they do once. Phones added after it learn it when they join.
- **A self-hosted relay changed while phones are away** strands them until they next connect at home (section 1, (b)).
- **"Removed" while away:** a removed phone away hears nothing, since answering it would hand it the home's addresses ([section 3](#the-gate-before-the-handshake-new-and-required)). It says it cannot reach the home, and hears "removed" once it is back on the home network. The same goes for a guest whose time is over: its own clock tells it so first.
- **Sensitive commands from away, when an admin keeps them for use at home** ("Open doors only at home", off by default): the door stays shut from the street, the phone says so on the button, and the person uses their key.
- **Heavy things over plan B** (a large picture on a screen, many tiles at once) are slowed by the relay's limits. Commands and states are small.

## 7. Homes behind carrier-grade NAT
Homes behind carrier-grade NAT are common. The address on the outside of the household's router belongs to the carrier, not to the home, so no port can be forwarded there even by hand. The first real test will be run from such a home.

**What is known:**
- **iroh's own NAT tests** (`tests/patchbay/nat.rs` in iroh 1.5.0) use three kinds of NAT:
  - **Open:** endpoint-independent mapping and filtering;
  - **Moderate:** endpoint-independent mapping with address-and-port-dependent filtering, "the typical home router";
  - **Strict:** endpoint-dependent mapping with random ports, "symmetric".

  Every pair punches through to a direct path except Moderate × Strict, Strict × Moderate and Strict × Strict. Those are marked `#[ignore = "not yet passing (and likely can't without port guessing)"]`, and such connections stay on the relay.
- **A home behind carrier-grade NAT has two NATs in a row:** its router's and the carrier's. Together they map by endpoint only if both do, and filter as strictly as the stricter of the two. So the home behaves like a Strict NAT exactly when the carrier's NAT maps by endpoint.
- **What the standards require of a carrier's NAT:**
  - RFC 4787 REQ-1: "A NAT MUST have an 'Endpoint-Independent Mapping' behavior". RFC 6888 REQ-1 makes a carrier-grade NAT fulfil those requirements.
  - RFC 6888 REQ-7 recommends endpoint-independent filtering.
  - RFC 6888 REQ-9: a carrier-grade NAT "MUST implement a protocol giving subscribers explicit control over NAT mappings", which "SHOULD be the Port Control Protocol".

  Not every carrier follows them, and which kind of NAT a given carrier runs cannot be known in advance: it has to be measured.
- **IPv6:** many carriers that put IPv4 behind carrier-grade NAT also give IPv6. Between two IPv6 addresses there is no NAT at all, only the router's firewall, which hole punching handles as it handles a typical home router. If both the home and the phone's mobile data have IPv6, the carrier's IPv4 NAT does not matter.
- **n0's figures:** "roughly 9 out of 10 network configurations allow a direct connection", and failures concentrate "in some corporate firewalls or cellular networks". These are not figures for carrier-grade NAT, and no share is claimed here.

**What the first real test must measure** (iroh's network report gives most of it: whether the mapping varies by destination, for IPv4 and IPv6, and the global addresses):
- for the home and for the phone on mobile data: whether each has a global IPv6 address, and whether its IPv4 mapping varies by destination;
- whether the connection became direct, after how long, and on which family;
- over half an hour, the share of time on plan B, and every switch between plan B and a direct path;
- the round trip on each path.

The expectation is written down only after that.

## 8. How it will be tested

**In CI, without the internet.** iroh 1.5.0's `test-utils` feature, as a dev-dependency of `vesta-link` only, provides:
- `iroh::test_utils::run_relay_server()`: a relay on `127.0.0.1` with a self-signed certificate and QUIC address discovery;
- `CaTlsConfig::insecure_skip_verify()`, gated behind `test-utils`, for the endpoints that use that relay.

Every endpoint gets an explicit `RelayMode::Custom` with that relay, so no test can reach n0. `Builder::clear_ip_transports()` makes a phone relay-only, to force plan B on one machine. The tests (`tests/away.rs`, plus unit tests):

1. **Plan B:** a phone joined at home reaches its home through the relay alone (no IP transport).
2. **Strangers:** 100 made-up keys sending well-formed first packets through the relay get no packet back and take no handshake slot. Meanwhile a phone of the home connects, both at home and through the relay.
3. **What iroh still answers:** a test sends the two malformed packets of [section 3](#what-the-gate-cannot-stop-yet) through the relay and asserts the answers iroh 1.5 gives today. It fails the day iroh stops answering, so that this document and the threat model are corrected then.
4. **Removed:** a removed phone through the relay hears nothing and takes no slot; at home it hears "removed".
5. **Guests:** if guests are for use at home only, a guest through the relay is ignored. A guest's connection is refused when its path is not on the home network (unit test of the rule on a list of paths).
6. **Pairing:** pairing through the relay never reaches the hook, and a code used through the relay never pairs. Unit tests:
   - `from_home_network` refuses a relay path and iroh's own `fd15:70a:510b::/48` range;
   - the pairing hook answers the same whether a window is open or not to an address off the home network.
7. **A forging relay:** a relay that names the wrong sender (a test double in front of the relay) costs at most the relayed pool, and the home network's handshakes still go through.
8. **The pools:** unit tests of the gate's three pools. Senders that are not on the home network can never take a home-network slot, and one relayed key never takes more than its share.
9. **Switch off:** with the switch off, through joining and using the home, the test relay sees no connection at all from the home or its phones. Switching it off while a phone is connected tells that phone, and keeps a removal made just before.
10. **Relay down:** with the relay stopped, everything at home still works (pair, connect, use, find by name). A home whose address changed while its relay is unreachable is found by name without waiting for a relay attempt.
11. **The relay reaches the phone:** the phone learns the relay list at pairing and on connecting, and a change reaches a connected phone. `homes.json` keeps it as an optional field of version 2, which an older app reads and writes back without it.
12. **Relayed, then direct:** a connection that starts relayed becomes direct on loopback, and the phone then keeps the home endpoint's home-network address. Seen: within a second on one machine.
13. **Back home:** once a home-network path is in use, the phone closes its plan-B connection and its endpoint (the test relay sees the phone's key leave).
14. **Lookups:** none while the platform says mobile data (the network kind injected), and none while a plan-B connection lasts. On mobile data, no packet goes to a cached home-network address.
15. **0-RTT:** the phone's plan-B endpoint keeps no TLS tickets, and a second connection sends no early data.

**No test, example or development run contacts a real relay by default.**
- **The link's library default is no relay** (`LinkOptions::away` is `None`). Every test and example that does not ask for one runs without, and the tests that do ask for one use the relay for tests on loopback.
- **`vesta-hubd` and the app turn "Use it away from home" on by default in release builds only.** In a debug build, which is what `cargo test`, the end-to-end tests, `vesta-hubd --dev` and `pnpm tauri dev` run, the default list is empty unless a developer asks for it.
- **A developer turns it on deliberately** with `VESTA_RELAYS=default` (n0's list) or `VESTA_RELAYS=https://relay.example` (their own). For `vesta-hubd` that is the environment of the run. For an Android or iOS debug build it is the environment of the build, since an app on a device has none of its own.
- **Tests check this:** a debug build's default is empty, and a release build's is the default list (the decision is one function, `away::default_for_build`).

**By the owner, for real.** Step by step, with what each step settles, the time it takes and a results sheet: [`away-from-home-real-test.md`](away-from-home-real-test.md). A real iPhone on mobile data, against `vesta-hubd --dev --data-dir` on a Mac at home: the development home, with a door to open and real pairing, a debug build run with `VESTA_RELAYS=default` and `VESTA_MEASURE=1`. The measurement log (`vesta-link`'s `measure.rs`, debug builds only and off unless asked) writes every 10 s the path in use, its round trip and the network report's facts, kinds only, never an address:
- the hub on a spare port (not 18450, 18620 or 8080);
- the Mac kept awake (`caffeinate`), in a home behind carrier-grade NAT (the case to measure);
- n0's public relays (or the relay chosen in decision 5).

The run must show, and write down:
1. **The switch off** (an admin switched it off): the Mac's hub holds no connection to a relay (`lsof -nP -a -p <the hub> -iTCP:443` shows nothing; its own listener and the browser's connections to it stay, on the Mac). On mobile data the iPhone says that for now the home can only be used at home, and on the admin's phone how to turn it on again.
2. **The switch on** (the default):
   - the hub holds one TLS connection, to one relay of the list (one line for port 443);
   - its DNS questions are for the relays' names only;
   - nothing goes to `dns.iroh.link`.
3. **At home:** the iPhone connects over the home network and contacts no relay (its log).
4. **Wi-Fi off on the iPhone:**
   - the seconds until the panel is live again;
   - a light switched on from mobile data, with the time from the tap to the home saying on.
5. **Half an hour on mobile data:** every 10 s, the path in use (plan B or direct, IPv4 or IPv6) and its round trip, plus the network report's facts for both ends: global IPv4 and IPv6, and whether the mapping varies by destination ([section 7](#7-homes-behind-carrier-grade-nat)).
6. **Wi-Fi on again:** the iPhone back on a home-network connection, the plan-B one closed, and the seconds it took.
7. **The hub restarted while the iPhone is away:** the seconds until the iPhone is back.
8. **Removed from the panel while away:** the iPhone is cut off at once and says it cannot reach the home. Back on the home's Wi-Fi, it says it was removed.
9. **A code read from the panel by a phone on mobile data:** "You need to be at home, on the same Wi-Fi", and the panel lists no new phone.
10. **The switch turned off while the iPhone is away:** within seconds the iPhone says that for now the home is for use at home, and the Mac's relay connection is gone. Turned on again: the iPhone stays "only at home" while it is away, since it was told the home had no relay and learns the relays again at home (section 2); once on the home's Wi-Fi and off again, it is back from away.
11. **A door opened from mobile data**, with the iPhone's biometric prompt, and with "Open doors only at home" on: the button says the door can only be opened at home.
12. **The relays made unreachable from the Mac** (its firewall, or simply a relay that cannot be reached, `VESTA_RELAYS=https://relay.invalid`): at home the iPhone keeps working; away it says it cannot reach the home, in the words above.
13. **iOS on mobile data:**
    - whether iOS asks its Local Network question or blocks anything;
    - after a minute in the background, the seconds until the panel is live again.
14. **A guest's iPhone on mobile data** (a guest until tomorrow): it reaches the home, cannot open a door, and is cut off at its end time.
15. **The Android tablet, when there is one:** a night in Doze with the screen off, counting relay reconnections in the log, and a phone on mobile data reaching it in the morning.
16. **The phone's prompt, failing closed** (biometrics only, the default), on the real iPhone at home:
    - opening a door asks for Face ID, and the door opens only after it;
    - cancelling opens nothing and says nothing;
    - Face ID failed until it locks: the door does not open with the passcode, whatever iOS asks for, and the phone says "Too many tries";
    - with Face ID switched off for VESTA in the phone's settings, the phone says it cannot confirm, and the wall panel still opens the door.
17. **The check tied to the faces and fingerprints set up** (section 3), on the real iPhone and, when there is one, an Android phone:
    - an iPhone that joined before this version: its home screen says "One more step"; a door says "confirm it's you once at home"; away, "Confirm it's me" says "Do this at home"; at home it ties with Face ID and no PIN, and the door then opens after Face ID;
    - adding a second Face ID appearance (iOS "Set Up an Alternate Appearance") or a fingerprint (Android): no prompt is shown for a door, the phone says the faces or fingerprints changed, at home and on mobile data, and the wall panel still opens the door;
    - at home, "Confirm it's me": the settings PIN first (a wrong one counts, as on the panel), then the prompt; the admins' panel says the PIN was typed on that phone; the door opens again after the prompt;
    - on Android, removing one fingerprint of several changes nothing; removing them all does;
    - joining a new home: its first screen asks "One more step"; "Not now" leaves it for later.
18. **The head start** (1 s; item 4c of section 9), from the iPhone's `attempt` lines:
    - at home, the home network connects well within it, and plan B does not start;
    - on mobile data, plan B at once and nothing to the home network;
    - on a Wi-Fi that is not the home's, plan B starts when it ends (or as soon as the home's addresses refuse), and the panel is live soon after.

## 9. The implementation plan
Each is one pull request with its tests, in this order.

1. **The gate.**
   - `accept_loop` checks the sender before Retry. A relayed phone key gets a slot from a relayed pool. Every other relayed key (removed and ended ones included), custom transports and iroh's own mapped range are `ignore()`d.
   - Home-network senders get a pool the others cannot use.
   - The pairing hook checks the address before the window.
   - A test relay for `vesta-link`'s tests (iroh's `test-utils` as a dev-dependency).
   - **For a household:** production keeps relays off, so only the pools and the hook's order change.
   - **Tests:** CI tests 2 to 4, 6 to 8 (with relays switched on in the test only).
   - **Needs the owner:** no.
   - **Built**, with the guests' rule both ways (`GuestReach`, default at home only) so that decision 3 is a configuration. The forging relay (CI test 7) is covered by the hook and a unit test of the pools, not by a relay double. Early data through the relay is refused by the hook before anything is read. A replayed flight could not be tested on one machine (`pairing.md`, "Differences", 0-RTT).

2. **The home reachable away (library; the apps keep it off until 4).**
   - The design updated with the owner's decisions (first commit).
   - `away::RelayList`: the list, its JSON form and its payload form (for invitations, later), with strict checks; `away::default_relays`, the one place the default list lives.
   - The second endpoint (`LinkOptions::away`, `LinkHost::set_away`), sharing the gate and the pools, use only.
   - The home tells its phones its relays: in `PairResponse` (optional, so older phones ignore it), and after every connection and on every change, on a one-way stream the home opens.
   - The phone keeps them: an optional field in `homes.json` version 2.
   - `GuestReach::Anywhere` as the default (decision 3).
   - **For a household:** nothing yet: the apps do not pass `away`.
   - **Tests:** CI tests 9 to 11, and a home with no internet (relay unreachable, its name not resolving).
   - **Needs the owner:** decision 1 (taken).
   - **Built** (`pairing.md`, "Implementation status"). The test relay's own access control counts who the relay hears from, so "switched off, the relay never hears from the home" is checked at the relay. With the second endpoint, a connection at home can no longer gain a relayed path, so the guests' path rule of the first pull request only matters for `GuestReach::AtHome`. (The fourth pull request applies the same rule to every phone on the home's own endpoint.)

3. **The phone: home network first, plan B after.**
   - The head start, and the home network tried on Wi-Fi or Ethernet only.
   - The plan-B endpoint while needed, with no tickets and no public DNS.
   - Network changes, back home (the endpoint closed), saving paths as they come into use.
   - The wait for a refusal.
   - Lookups alongside plan B and never on mobile data.
   - Attempts through a relay that has not answered for an hour backed off to once every 10 minutes.
   - "The long way" in `LinkState`.
   - **Tests:** CI tests 1, 12 to 15.
   - **Needs the owner:** decision 1 (taken).
   - **Built** (`crates/vesta-link`, `proxy/upstream.rs`, `client.rs`; `pairing.md`, "Implementation status"). Where it differs:
     - **The kind of network** comes from the app through `PhoneProxy::set_network` (`NetworkKind`: on the home's kind of network, on mobile data, or not known). Until the apps call it (the fourth pull request, from Android's callbacks; item 4c on iOS, from its path monitor), it is "not known" and counts as a network that may be the home's: the home network first, plan B after the head start.
     - **Saving paths:** the home tells its home-network addresses in `LinkInfo` instead (section 5, "Where the home answered").
     - **"The long way"** is `LinkStatus::long_way`, next to `LinkState`, so every place that reads the state is unchanged.
     - **The plan-B endpoint** is also closed when the home says it has no relays any more, when the phone is removed, and between the rare tries once plan B has found nothing for an hour (any connection, network change or request on screen starts the hour again). A test caught the first: switched off while a phone was away, the phone's endpoint stayed on the relay.
     - **A report from the system** drops a connection made at home only when it says mobile data; any other report makes iroh look at its paths again. An attempt under way stops the moment the phone says mobile data.
     - **iroh's NAT traversal** still probes the home's private addresses from a plan-B connection on mobile data (section 5, "Not what the phone sends").
     - **On one machine** hole punching turns a plan-B connection direct within a second, so the tests watch whether a connection was made through plan B, not only whether its path in use is a relay.

3b. **The phone's biometric prompt** (asked for after the third, before the fourth).
   - The system's prompt before a sensitive command, on Android and iOS, through Tauri's biometric plugin called from Rust; the app sends the command itself only on success, with a header the page cannot send.
   - Biometrics only (`PHONE_CODE_ALLOWED` off; the owner's decision 7); both sets of words written.
   - The home records how a command was confirmed (`Confirmation`), for the fourth pull request to refuse anything but the phone's prompt from away.
   - **Tests:** the home's route and the header only from a phone's link; the proxy dropping the page's `vesta-` headers; the app's answers failing closed; the page's path through the phone.
   - **Built** (`pairing.md`, "Implementation status"). Built into both debug APKs in the fourth pull request (Gradle fetches `androidx.biometric` from Google's Maven as part of the ordinary build); not run on a phone yet: the owner's real test does.
   - **Next:** tie the check to the faces and fingers set up when the phone joined (item 4b).

4. **The switch, the doors and the words.**
   - The home's setting, on by default (a file in the home's folder; admin-only, PIN on the panel), and the notice at the end of the first run.
   - `vesta-hubd` and the app with the hub pass it to the link: the default list in release builds, none in debug builds unless `VESTA_RELAYS` asks; the household's own relay as an option for now.
   - Sensitive commands from away: refused unless the phone's own prompt confirmed them (`Confirmation::PhoneBiometrics`, built in the pull request before this one), so a build without the prompt cannot open from away; and "Open doors only at home" for admins, off by default.
   - Admins told of each phone's first use from away.
   - The phone's sentences in English and Spanish.
   - `network_change` and the kind of network from Android's callbacks (tablet and phone); the JNI context for iroh's DNS on Android.
   - **Tests:** CI test 5, web unit tests, end-to-end against `vesta-hubd`, `apps/tauri` unit tests.
   - **Needs the owner:** decisions 2, 3, 4 and 6 (taken).
   - **Built** (`pairing.md`, "Implementation status"). Where it differs or adds:
     - **The household's choice** lives in `away.json` in the home's folder (`vesta-hub`'s `away.rs`), read before the link starts.
       - No file: on, doors from away.
       - A file this version cannot read: off, and doors only at home. A damaged file never opens the home to the internet.
       - `GET`/`PUT /api/v1/away` are admin settings, and changing either switch takes the settings PIN.
       - Saved, then live: the file is put back if the link cannot switch.
       - Read before the first phone is served (`HubOptions::away_file`): doors kept at home hold from the first request after a restart.
       - What the switches show is what the link does: an endpoint for away that could not start shows as off, and "Yes" starts it again.
       - **From away, an admin's phone can only make them stricter.** Switching use away from home off, or doors from away back on, is refused there (`at_home_only`, before the PIN is asked): the first would cut the phone's own connection halfway, and a copied key with the PIN must not undo the second. It is done on the wall panel or on a phone at home.
     - **"From away"** means a connection that came in on the home's endpoint for away. Through it, a phone stays "from away" even after its path turns direct.
       - **The home's own endpoint is for the home network only**, whoever the phone is: the gate checks the path at the handshake (`close::HOME_ONLY` otherwise), and the home closes the connection once none of its paths is on the home network any more (the rule guests kept at home already had; a global IPv6 address in the home's own /64 counts). Without it, a phone that reached that endpoint from the internet (a global IPv6 address the router lets in) would count as at home and skip the rules below; the code review found it. A phone that walks out with its connection open is cut off and comes back through the endpoint for away, "from away".
       - **Not seen:** a path QUIC migrates to a new address (section 3's limit).
       - **Stricter than needed:** a phone on plan B at home (an iPhone without "Local Network", a Wi-Fi that keeps devices apart) is "from away" there too: its own prompt opens doors, a "yes" on a screen does not.
     - **Sensitive commands from away** are refused in two cases:
       - when an admin keeps doors for use at home (`at_home_only`);
       - unless the phone's own prompt confirmed them with a face or a finger (`phone_prompt_required`; a "yes" on a screen is not enough from away, nor the phone's code: decision 7).

       The phone asks its prompt before it learns that doors are kept at home, so the person may confirm and then hear "can only be opened at home". The phone's check is still the app's word, and is not yet tied to the faces and fingers set up at joining (section 3). Both are as they stand today.
     - **Which relays a build offers** is decided in one place, `away::default_for_build`:
       - `vesta-hubd --relays default|none|URL,…` (or `VESTA_RELAYS`);
       - the app with the hub: `VESTA_RELAYS` from its run, and on Android from its build too (a tablet has no environment of its own);
       - `--dev` offers none unless asked, in any build;
       - a value that is not a relay list: `vesta-hubd` refuses to start; the app offers no relay and logs why, and phones still use the home at home (`AGENTS.md`, rule 7).
     - **The first use from away** is kept per phone (`clients.json`, `used_away`, optional), so admins hear it once. A restart before it is saved tells them once more, never not at all.
     - **The network in use on Android:**
       - The panel plugin follows `ConnectivityManager`'s default network (`NetworkWatch.kt`, `ACCESS_NETWORK_STATE`), and every Wi-Fi or Ethernet network. It says "mobile data" only while none of those is connected: a home whose internet is down leaves the phone on its Wi-Fi with mobile data in use, and there the home network is still tried first. Whether Android then sends to the home network (it sends through the network in use unless told otherwise) is for the real test.
       - The phone's app tells its proxy the kind of network.
       - The tablet's home has both its endpoints look at their paths again (`LinkHost::network_change`).
       - iOS reports it since item 4c, from its path monitor, by the same rules.
     - **Left as they are** (the code review's smaller points):
       - The first use from away is marked before anyone hears it: an admin whose panel is not connected at that moment does not hear it later.
       - An admin's own phone hears about its own first use from away.
       - The switches are read when Settings, Phones opens; another admin's change meanwhile shows when it opens again.
       - A home that offers no relay (`--relays none`, a debug build) and one switched off look the same to a phone: an admin's phone there is told to turn on a switch the panel does not show.
     - **iroh's DNS on Android** needs the app's JNI context. Tauri's window layer (tao) initialises the same `ndk-context` crate iroh's resolver reads, when the activity starts, so nothing is added: the alternative, `iroh::dns::install_android_jni_context`, is `unsafe`.
       - The day the hub starts from its service without the panel (`android-hub.md`), this must be looked at again.
       - The owner's real test shows whether relay names resolve on the tablet and the phone.

4b. **The check tied to the faces and fingers set up at joining** (asked for after the biometric pull request; section 3, "The fix").
   - Android: a key per home in the Keystore, invalidated by a face or finger added, made only at a tie (`ConfirmTie.kt` in the phone plugin). iOS: the biometry state from the check compared with the one kept (`PanelPlugin.swift`). Tauri's biometric plugin is gone: it kept one key for the whole app, made a new one when that was invalidated, and cannot read iOS's state.
   - The tie of each home is kept with it in the phone's list of homes (`homes.json`, `tie`, optional and opaque to the link); a tie the app cannot read counts as changed. Joining the home again starts without one.
   - `POST /api/v1/phone-check` (`vesta-hub`'s `phone_check.rs`): members' and admins' phones, on the home network only, with the settings PIN when sent; the admins hear it (`phone_check_again`) and every wrong PIN (`phone_check_wrong_pin`); three wrong PINs a day per phone.
   - **Code review** (a separate reviewer; section "Review of the tied check's code" below).
   - The page: "One more step" on the home's screen for a phone not tied yet, "Doors stay shut from this phone" after a change, with the PIN pad; two new reasons a door did not open.
   - **Tests:** the hub's route (who, from where, the PIN, the admins' alert); the app's decisions before any prompt (guest, not tied, unreadable is changed, the tie's form); iOS's comparison; the link's storage of the tie; the page's flow and words. The native code is compiled in the Android and iOS builds, not run.
   - **Needs the owner:** item 17 of the real test.

4c. **The kind of network on iOS** (asked for after the real test was prepared): iOS had no counterpart of `NetworkWatch.kt`, so an iPhone on mobile data still knocked at the home's private addresses (it never looks the home up by name: Bonjour is not wired on iOS), and the head start could not be measured.
   - **The system's path monitor** (`NWPathMonitor`, the Network framework) in the panel plugin's Swift (`PanelPlugin.swift`), with one more each kept to Wi-Fi and to Ethernet.
     - The extra two tell whether such a network is joined at all, used or not: a Wi-Fi with no internet while iOS carries the traffic over mobile data. That is what Android's second callback does.
     - `watchNetwork` starts them, once, on a queue of their own. It answers the path once the system first said it, at most half a second later; before its first update, a monitor's path is an empty, unusable one.
     - A change is sent as a `panel` event only when something that decides the kind changed, or which Wi-Fi or Ethernet is in use (its interface and gateways, compared in Swift and never sent). A signal of mobile data coming and going while on Wi-Fi is no change.
     - Nothing waits for the main thread.
   - **Before the proxy starts:** Rust registers its listener first (Tauri's list of listeners must not change while events are sent), then starts the monitors, and gives the answer to the proxy to start with (`ProxyOptions::network`, `phone/ios.rs`).
     - The phone's first try at its home already knows the network, so on mobile data it sends nothing to the home's own addresses, not even at start.
     - A change while the proxy is starting is told once it is there.
     - Android now does the same at start (`android::network_now`); before, its first try ran as "not known".
   - **Only facts leave Swift:** whether the path is usable, which kinds of interface it uses and has (Wi-Fi, Ethernet, mobile data, another), and whether it costs. Rust turns them into Android's three kinds by the same rules (`NetworkPath::class`), and tells the proxy as Android does (`phone/network.rs`):
     - **local** when the path uses Wi-Fi or Ethernet;
     - **mobile** only when it uses mobile data with no Wi-Fi or Ethernet there at all;
     - **not known** otherwise. "Not known" behaves exactly like local: the home network first, plan B after the head start.
   - **What that means:**
     - **A VPN:** iOS shows its tunnel as another kind of interface.
       - If iOS also reports the Wi-Fi or the mobile data under it, the kind is theirs; if not, it is not known, which behaves like local.
       - Which of the two iOS does was not seen here: there is no VPN in the simulator.
       - A VPN into the home's own network, used over mobile data, still reaches the home the long way when the kind is mobile: the phone does not try the home's addresses there. Android does the same.
     - **A personal hotspot the iPhone joined:** Wi-Fi, so local (a costly one).
       - The home network is tried first, and on someone else's hotspot plan B follows after the head start.
       - A home whose network is a hotspot has its home network there.
       - **The iPhone's own hotspot,** shared with others: its own path is still mobile data, so mobile, unless iOS lists the hotspot's own interfaces as Wi-Fi or Ethernet, which makes it not known (the safe side). Not checked: no hotspot in the simulator.
     - **A Wi-Fi with no internet:** while that Wi-Fi is joined, never mobile data.
       - It is not known if iOS carries the traffic over mobile data meanwhile, and local if it keeps the Wi-Fi.
       - Either way the home network is tried first: a home whose internet is down is still there.
       - It rests on the Wi-Fi monitor calling such a Wi-Fi usable. That is expected, since it has a route to the home network, but not checked on a phone: the real test's step 12b unplugs the home's internet to see it.
   - **The measurement log writes each attempt** to reach the home (`attempt`): which way, when, why plan B started (its head start over, the home network failed, or mobile data), a lookup by name, a round cut short by mobile data, and which connected. That is what settles the head start in the real test.
   - **Tests:**
     - the mapping as a pure function, over every case above;
     - the event's JSON;
     - **in the simulator** ("VESTA test", iOS 27.2):
       - the app starts with the monitor, without waiting for the main thread;
       - the monitor answers, and the Mac's network comes out "local" (the log's "the network in use" line);
       - the simulator has no mobile data, and the Mac's network was not changed. Mobile data, the head start and a Wi-Fi without internet are for the real test (steps 5, 12b and 14); a VPN and the iPhone's own hotspot only if the owner has one to try (step 6).

5. **The real test** above, with its numbers written into this document, and the fixes it calls for.
   - **Prepared:** the steps in order for the owner alone, at home ([`away-from-home-real-test.md`](away-from-home-real-test.md)), and the measurement log they read (`measure.rs`: `VESTA_MEASURE=1`, debug builds only; on a phone, set when it is built; kinds of address only, and a relay's name only when it is n0's). It reads iroh's network report, which iroh 1.5 offers only behind its `unstable-net-report` feature (no dependency of its own; its shape may change in a minor version, which would then fail to compile in `measure.rs` alone).
   - **Not in that run:** a guest's second iPhone, and the Android devices. The head start is in it since item 4c (its steps 3, at home, and 14, on a Wi-Fi that is not the home's).
   - **Tests:** by hand.
   - **Needs the owner:** decision 5, before a release.

**Merging:** each can be merged on its own, in order. Pull requests 2 and 3 change nothing for a household until 4 passes the setting to the link.

**Upstream, at iroh:** five requests, none blocking:
- a filter before QUIC for relayed packets from senders the application does not list;
- address candidates sent only once the hook accepts;
- the per-key entries freed;
- turning migration off on the home's side, or an event when a path migrates;
- a filter for the candidates a connection's NAT traversal probes (a phone on mobile data probes the home's private addresses).

## Decisions (taken by the owner, 2026-11-30)
The owner read the six decisions and answered them. Three go against the recommendation; they are his to take, and he took them knowing the costs listed here before.

1. **How a phone that is away finds its home: (b), publish nothing.** As recommended.
   - **Cost:** a phone that has not connected at home since the change cannot reach the home away until it does once. A household's own relay moved while phones are away strands them until they are home.
   - **The owner's question:** what about inviting someone who is not at home? That is a new requirement (adding a phone from away, by invitation). It collides with "pairing stays home-only" and is being designed separately. Asked of this design: the relay list is a value a payload can carry ([section 1](#b-publish-nothing-the-phone-learns-the-homes-relay-at-home)). Pairing stays home-only here.
2. **On by default.** Against the recommendation: "It must be on out of the box, and an admin switches it off from the panel."
   - **Cost:**
     - every home holds a connection to n0's relays from its first start, and n0 sees its public address and when it is on;
     - anyone with the home's key (in every code the panel has shown) can tell whether it is online;
     - every home depends on a service its operator calls "suitable for development and testing" to be used away.
   - **What the household sees:** a sentence at the end of the first run and the switch in Settings ([section 2](#2-on-by-default-switched-off-by-an-admin)).
3. **Guests from away too.** Against the recommendation: "A temporary guest must have access from outside."
   - **Cost:** a guest's lost or copied phone can use the home from anywhere until its end time or its removal, not only from the home's Wi-Fi.
   - **What holds:** the end time, everywhere (the gate checks it against the clock), and no sensitive commands for guests. `GuestReach::Anywhere` is the default; `AtHome` stays an option of the link that nothing surfaces.
4. **Sensitive commands from away.** Against the recommendation: "You must be able to open from outside the home."
   - **Cost:** a stolen unlocked phone that gets past its biometric prompt, or a copied key that needs none, opens the doors from anywhere until it is removed. The biometric check is the app's word until the hardware-bound confirmation exists ([section 3](#what-else-changes)).
   - **What is built:** the role check as before, the biometric prompt on the phone (missing until now), and an admin's "Open doors only at home", off by default.
5. **The relay: n0's public relays** for development and the owner's test; the choice for a release is open.
   - **What n0 says:** the public relays are "suitable for development and testing", "we recommend that you do not use the public relays for production workloads", rate-limited by amounts n0 does not publish ("variable"), with "no uptime or performance guarantees", and run "for the latest major version" of iroh. That is what n0's documentation says (docs.iroh.computer, "Relays", "Add a relay", "Release policy"; iroh.computer, pricing), not a reading of it.
   - **Built:** the default list lives in one place (`away::default_relays`), so it can become "the project's relay first, n0's after it" without touching anything else. A household's own relay stays a setting.
6. **The words:** the drafted sentences, adapted to decisions 2, 3 and 4. They are listed in [section 2](#2-on-by-default-switched-off-by-an-admin) and [section 5](#what-the-person-sees), and again, every sentence in English and Spanish, in each pull request that adds them, so that the owner can change them there.

7. **The phone's code as a fallback for its biometric prompt: no, biometrics only** (the owner, 2026-11-30), knowing what the code review found: someone who knows the phone's code can add a face or finger of their own, and only the check tied to the faces and fingers set up at joining closes that (section 3).
   - **Cost:** a phone with no face or fingerprint set up cannot send sensitive commands; the wall panel, the key and the remote still work.
   - **Built:** `PHONE_CODE_ALLOWED` stays `false` and is offered as a setting nowhere.

Decided here (say if not):
- iroh's port mapper stays out;
- a household's own relay replaces n0's rather than adding to them;
- a home's relay list holds at most 6 (n0's four, and room for the project's own);
- the second endpoint for away, use only;
- admins are told the first time each phone uses the home from away (pull request 4), and, once notifications exist, it is pushed to their phones ([`notifications.md`](notifications.md)).

## Adversarial review
Before hand-in, a reviewer was given only this document, `AGENTS.md`, the code and the iroh sources, and told to break the design. It checked every iroh claim against the sources.
- **What it found holds:** no way to pair from outside the home network.
  - At the hook, a connection has only its handshake path.
  - iroh opens no other path before the handshake is confirmed.
  - `server_handshake_migration` acts on the client side only.
  - Nothing calls `into_0rtt`.
  - A forged relay stamp still fails the address check.
- **What it found wrong:** two central promises of the first draft, so the design changed.

Each finding was checked against the sources before it was answered.

| # | Finding | Answer |
|---|---|---|
| 1 | **Anyone with the home's key can tell whether it is online.** noq answers an unknown QUIC version and a too-short connection ID before any `Incoming` exists (`noq-proto-1.5.0/src/endpoint.rs`: version negotiation, `early_validate_first_packet`). Once the home has answered, the relay sends `EndpointGone` when the home drops. The key is in every code the panel shows. Also, `accept_loop` sends a Retry before looking at the sender | **Confirmed and stated.** The draft's "cannot even tell whether the home is online" is gone. The gate now runs before Retry. The leak is in [What the gate cannot stop yet](#what-the-gate-cannot-stop-yet), in the threat model, and in the on/off weighing. The fix belongs in iroh (a filter before QUIC for relayed senders), to be raised upstream; a household's own relay with `AccessControl` closes it for that home. CI test 3 pins today's behaviour so it is noticed when it changes |
| 2 | **A stranger on the internet can keep phones out at home.** QUIC address discovery runs on the link's own socket (`iroh-1.5.0/src/socket.rs`), so turning relays on maps the link's port on the router or carrier NAT. Behind endpoint-independent filtering, or IPv6 without a firewall, anyone who knows that address can reach it. The 64 handshake slots are shared, and an IPv6 source is a /64 | **Confirmed; the design changed.** Home-network senders get a pool that others can never use; internet senders keep Retry and the per-source limit in their own. Part of the first pull request, with a unit test (CI test 8) |
| 3 | **A removed phone that completes a handshake gets the home's current addresses, and can make the home probe addresses of its choosing.** iroh registers the connection and queues its address candidates before the `after_handshake` hook (`iroh-1.5.0/src/endpoint/connection.rs`, `remote_state.rs` `update_qnt_candidates`); it also answers "reach out" frames | **Confirmed in the code (whether the frames leave before the close was not run).** Removed and ended keys are now ignored through a relay. The phone says it cannot reach the home, and hears "removed" at home (section 6). Direct handshakes from strangers keep this, as the threat model already said for v1. The fix (candidates only after the hook) is the existing upstream item |
| 4 | **Each made-up key costs memory iroh never frees** (`relay_addrs` in `iroh-1.5.0/src/socket.rs`), and the relay's single queue toward the home (512 packets, `iroh-relay-1.5.0/src/protos/relay.rs`) can be filled, blocking plan B, not only slowing it | **Confirmed and stated** in "What it costs the home to refuse". Eviction is the third upstream item. The home network is unaffected |
| 5 | **"Guests at home only" cannot rest on the relay gate:** a guest at home receives the home's public address, and paths can be added after the hook | **Confirmed; the design changed.** A guest's connection must be on the home network, and is closed when a path off it appears (decision 3, CI test 5) |
| 6 | **Privacy understated:** the relay path stays open beside a direct one (relay paths idle out after 30 s, `RELAY_PATH_MAX_IDLE_TIMEOUT`, and are kept); the plan-B endpoint holds its relay connection and runs network reports every 20 to 26 s while it lives; direct paths show each end's public address; QUIC's first packets carry `vesta/api/1`; phones away send to cached private addresses on every network | **Confirmed; stated, and the design changed.** The relay operator's and networks' rows now say so. The plan-B endpoint is closed, not only its connection, when the phone is home. The home-network attempt runs on Wi-Fi or Ethernet only. A neutral protocol name is noted as a later hardening |
| 7 | **Rule 8:** sensitive commands from anywhere with a copied key are not discussed, and telling admins of a first use from away should not be deferred | **Agreed.** New [decision 4](#decisions-taken-by-the-owner-2026-11-30) (recommended: at home only until hardware-bound confirmation exists). The notice to admins moved into pull request 4 |
| 8 | **Lifecycle:** phones away when the switch goes off keep dialing the relay; rebuilding the endpoint must keep the in-memory removals; `homes.json` version 3 would make an older app refuse every home | **Agreed.** Switching off tells connected phones, and others back off to once every 10 minutes. Only the endpoint is rebuilt (CI test 9). The relays are an optional field of version 2, which an older app ignores and writes back without (they are relearned) |
| 9 | **Rule 7 and the at-home rule:** a lookup only after plan B fails delays a home with no internet and a new address; addresses are saved only at connect, so a relayed start caches nothing; an iPhone without Local Network goes through n0 at home | **Agreed.** The lookup now runs alongside plan B on Wi-Fi (cost: one lookup seen per Wi-Fi joined). Paths are saved as they come into use. The iPhone case is stated as a deviation from "no cloud round-trip at home", with a hint to the person |
| 10 | **Hardening:** iroh reports an unmapped address as an IP in `fd15:70a:510b::/48`, which `is_home_network` accepts as unique-local; custom transports should be ignored; the phone's plan-B endpoint needs `FallbackMode::Never`; the pairing hook says "window closed" before "not direct", telling an internet peer when "Add a phone" is open; Tailscale's IPv6 range counts as home network | **Adopted** in the first pull request: the range, custom transports, the hook's order. `FallbackMode::Never` on the phone is in the third. Tailscale's `fd7a:115c:a1e0::/48` is a v1 matter (the hub would have to be on the tailnet) and is recorded here rather than changed: a home that runs Tailscale on the hub lets its tailnet pair |

Not adopted: dropping relayed `vesta/pair/1` attempts from known keys before the handshake by reading the ALPN with `Incoming::decrypt()`. The hook refuses them already, and the cost is a handshake from the relayed pool, which only the home's own phones can reach.

### Review of the first pull request's code
The gate was attacked the same way once built: a reviewer with only the diff, this design and iroh's sources, told to get a handshake past the gate or to keep a phone out at home. It found no way past the gate, and no way to pair from off the home network.

| # | Finding | Answer |
|---|---|---|
| 1 | A guest's connection made at home can go on from away by QUIC migration: the home allows it (noq's default), iroh 1.5 cannot turn it off, and iroh keeps the path's old address in view | **Confirmed in the sources; recorded** as a limit of "guests at home only" (decision 3) and of telling a request from away. Raised upstream as the fourth request. A stock phone opens a new path when its network changes, and that one is seen |
| 2 | The guests' watcher cut a guest at home whenever any path elsewhere opened (iroh tries every address it knows: another subnet, a VPN, IPv6 over mobile data), and the phone reconnected at once, in a loop. With the default, that changed homes today | **Fixed.** A guest is cut only once no path at home is left, with one rule for the hook and the watcher (`at_home`). A test shows a guest at home keeping its connection beside a relayed path |
| 3 | A guest whose time ended could get a relayed handshake for up to half a second (the gate's copy is refreshed on the tick), which would hand it the home's address candidates | **Fixed.** The copy holds each guest's end time and the gate compares it with the clock |
| 4 | Section 3 said too much: noq also answers an Initial with a stale or foreign Retry token (`INVALID_TOKEN`); "no crypto" ignores the Initial keys QUIC derives; carrier neighbours in `10/8` look like the home network | **Corrected** in section 3. The token case needs a token given out over IP in the last 15 s, so it tells nothing new and is not pinned by a test |
| 5 | Nits: an untyped refusal from `may_pair`; a clippy allowance in the builder | **Typed** (`PairRefusal`). The allowance stays: it keeps the tests' relay out of production code |

### Review of the second pull request's code
The home reachable away (the second endpoint, the relay list) was attacked the same way: a reviewer with only the diff, this design and iroh's sources. It found no way to pair from outside and no stranger past the gate.

| # | Finding | Answer |
|---|---|---|
| 1 | Phones connected through the relay were never told the switch went off: the news was sent, then the endpoint closed at once, and noq may drop data it has not delivered | **Fixed.** Phones connected through the endpoint that is going are told first and waited for (their acknowledgement, up to 2 s), then their connections close with a code of their own (`AWAY_OFF`) that the phone keeps as "no relay any more" even if the news was lost. Tested with a phone connected through the relay |
| 2 | The new list was told before the new endpoint existed, nothing undid it if binding failed, a caller giving up halfway left it half done, and the old relay follower could publish after the switch | **Fixed.** Bind first; only a list somebody listens on is told. The follower is stopped before anyone is told. Each change runs in a task of its own under one lock |
| 3 | One relay entry this version cannot use made the whole `homes.json` unreadable, or failed a pairing the home had already accepted | **Fixed.** Lists a phone receives are kept as text and read leniently (`RelayList::received`): what it cannot use is dropped, never an error. The strict check stays for a list an admin sets and for the payload form |
| 4 | A list could point inside a network (private or loopback addresses, `localhost`, single-label names), and iroh would send fixed requests there, one of them in plain HTTP (the captive-portal check) | **Fixed.** A received list keeps only relays on the internet (a global address, or a name with a dot that is not a local one); loopback only from a home that is itself on loopback. The captive-portal check is off on the away endpoint. A name that *resolves* to a private address is for the phone's plan-B endpoint to refuse (its DNS answers filtered): the third pull request |
| 5 | Nothing recorded that the link was shut down, so a later switch could start a second endpoint with the home's key | **Fixed:** a shut-down state that refuses to start |
| 6 | Two lists sent close together could arrive out of order | **Fixed:** each carries a number; the phone keeps the later one |
| 7 | A home could keep the phone rewriting `homes.json`, a slow stream could stall the learner, and the learner kept the connection open after the proxy stopped | **Fixed:** at most one write every 5 s (the latest kept), 5 s to read each message, and the learner ends with the home's activation |
| 8 | "Nothing changes for a household" was not quite true: guests now default to "from away", so the watcher that kept them at home is off today | **As decided** (decision 3). Also fixed: the same list twice no longer restarts the endpoint |
| — | Nits: a misleading error, a dropped endpoint not closed, a name with and without its final dot counted twice | **Fixed** (`LinkHostError::Away`, a close spawned on drop, one relay) |

### Review of the third pull request's code
The phone's side was attacked the same way: a reviewer with only the diff, this design and iroh's sources, told to find a relay heard when it should not be, a packet or a lookup on mobile data, and races in the phone's connection loop.

| # | Finding | Answer |
|---|---|---|
| 1 | A phone removed (or a guest whose time ended) while connected the long way kept its plan-B endpoint on the relay for as long as the home stayed on screen | **Fixed:** plan B is closed before the phone says "removed"; a test removes a phone that is away and watches the relay |
| 2 | The kind of network was read once per attempt: a phone that moved to mobile data during an attempt kept sending to home-network addresses (and could look the home up) for up to 20 s | **Fixed:** an attempt, and a try to come home, stop the moment the phone says mobile data, and plan B starts at once |
| 3 | Coming home was never noticed on a home network with global IPv6 addresses, where iroh may prefer such a path | **Fixed:** a path in the phone's own /64 counts as at home (the rule the home already used for guests) |
| 4 | Once plan B had found nothing for an hour, nothing brought it back: not reaching the home, not a new network, not a request on screen | **Fixed:** any connection and any network change start the hour again, and a request waiting on screen may always try plan B (attempts stay at least the backoff's shortest gap apart) |
| 5 | On mobile data, iroh's own NAT traversal on a plan-B connection probes the addresses the home's second endpoint offers, home-network ones included | **A limit, written down** (section 5, "Not what the phone sends"): iroh 1.5 cannot filter the probes it sends. A fifth request upstream. Making plan B relay-only on mobile data would remove direct paths there altogether |
| 6 | "The long way" could stay wrong after a race between a connection being taken and its paths changing, or be written by a connection already replaced | **Fixed:** the connection, the state and the long way change together under one lock; a connection's follower writes only while it is the one in use, from its first reading on |
| 7 | A switch-off could be overwritten by a list the learner had not written yet | **Fixed:** the learner keeps no relays from a connection closed as switched off, and the loop waits for it (up to 2 s) before acting on the end |
| 8 | The addresses a home tells could push out the one where it answered | **Fixed:** the address where it last answered stays first; told ones go after it |
| 9 | A relay name could resolve to nothing usable on an IPv6-only network with NAT64 | **Fixed:** an address in NAT64's well-known prefix counts by the IPv4 address inside |
| 10 | Every report from the system dropped a connection made at home, so chatty callbacks would keep dropping it | **Fixed:** only a move to mobile data drops it; any other report makes iroh look at its paths again |
| 11 | Endpoints dropped without being closed (iroh logs an error and aborts): a connection made at home when it ends or is refused, an attempt cancelled halfway, a close cut short by the home leaving the screen | **Fixed:** a connection made at home closes its endpoint when dropped, and closes run in tasks of their own |
| 12 | One address the phone could not read made it skip the whole message, relays and a switch-off included; the phone kept addresses a code would never carry; the write limit was per connection | **Fixed:** addresses travel as text and are read leniently, with the home's own rule; the write limit is per home |
| 13 | Tests: the 0-RTT test ran two endpoints with one key on one relay at once; some assertions could not fail; three cases untested | **Fixed:** one endpoint at a time; the weak assertions replaced; new tests for the phone at home (the relay never hears from it), removed while away, and mobile data with nothing found (no packet, no lookup, the relay left between rare tries) |
| — | Nits: indexing a list, waiting out the head start after the home network had already failed, binding an endpoint with no address to try, a network change cutting the backoff below its shortest gap | **Fixed** |

### Review of the biometric pull request's code
Attacked the same way: a reviewer with only the diff, this design, the plugin's sources and Apple's headers, told to get a sensitive command past the phone's check. It found **no way for the page, or another app on the phone, to send the confirmation**:
- the header is dropped in every spelling;
- the home reads it only on a phone's link;
- the page has none of the plugin's commands;
- every failure of the prompt sends nothing.

| # | Finding | Answer |
|---|---|---|
| 1 | Biometrics only does not stop a thief who knows the phone's code: they can add their own face or finger, which then passes (Android's plugin re-creates its key; iOS compares nothing) | **Written down** (section 3), with the fix proposed as the next step: it changes joining, so it is for the owner to see first |
| 2 | A phone whose first question to the app failed would, for the whole session, confirm on screen instead of with the prompt | **Fixed:** the page asks the phone whenever it runs in the app, and confirms on screen only in a browser or where the wall panel's commands answer |
| 3 | A command confirmed for one home could go to another put on screen while the prompt was up | **Fixed:** it goes to the home on screen when the person asked, or nowhere (a test switches homes meanwhile) |
| 4 | A command whose answer was lost was reported as "nothing was sent", inviting a second pulse on a gate | **Fixed:** "sent, no answer" waits for the device to show it, as on the WebSocket |
| 5 | The page chooses the sentence the prompt shows, and nothing ties it to the command | **Written down:** the page is the app's own; the hardware-bound confirmation signs the command |
| 6 | iOS reads whether Face ID can be used once, when the app starts | **Words fixed:** the phone says to open VESTA again |
| 7 | Some failures gave the wrong advice (Face ID turned off for VESTA said "set it up") | **Fixed:** "cannot check", with where to look |
| 8 | An empty sentence would stop the app on iOS | **Fixed:** a fixed sentence instead |
| 9 | A prompt that never answers left the button waiting | **Fixed:** two minutes, then nothing is sent |
| 10 | The new route did not check request ids as the WebSocket does | **Fixed** |
| — | Nits: an older home answered as "cannot reach your home"; the Face ID sentence said only doors | **Fixed:** "your home needs an update"; "opening or unlocking anything" |

### Review of the tied check's code
A separate reviewer read the whole change (item 4b) against the rules above. It found no path where a check confirms when it should not, and no way to replace a tie without the PIN.

| # | Finding | Answer |
|---|---|---|
| 1 | On iOS, a door after a change still showed Face ID first, then said "changed"; the documents said before any prompt | **Fixed:** the state is read without a prompt first |
| 2 | On Android, a key that exists but does not open the bytes, or one a phone's update broke, looked "tied" before a prompt: every door failed and nothing offered the way back | **Fixed:** every way the key cannot be used counts as changed (the PIN recovers it), and a door refused for the tie shows the notice again |
| 3 | A member's phone could guess the settings PIN through the new route, unnoticed, and lock the household out of its own PIN | **Fixed:** three wrong PINs a day per phone, fewer than the household's free ones, and the admins hear each |
| 4 | Two Android prompts at once would answer one of them never, or with the other's key | **Fixed:** one prompt at a time in the app and in the plugin, the unlocked key must be the one asked for, and a prompt holds no thread while it waits |
| 5 | A prompt asked for while the app was going to the background never answered | **Fixed:** refused at once as cancelled |
| 6 | Keys left behind: a tie cancelled, a home joined again, a removal that failed halfway | **Fixed:** a tie that does not finish forgets its key, a removal forgets it once the home is gone, and every start sweeps the keys no home keeps |
| 7 | A key's name came from the clock | **Fixed:** random, and never one in use |
| 8 | A newer phone app with an older wall panel could never tie, so it lost doors | **Fixed:** a first tie goes ahead without the home; one after a change waits for the update |
| 9 | Going back to an older app drops the tie | **Recorded** (section 3): Android refuses it without wiping the app's data |
| — | Nits: the admins' sentence in this document; away from home the phone asked for the PIN first; "Not now" hid the only way in; the alert channel's catch-up after a lag says "PIN changed" | **Fixed**, except the catch-up, which stays: what a lagging panel missed is a change either way |

## Sources: what was verified and where
Read for this design: iroh 1.5.0, iroh-relay 1.5.0, iroh-dns 1.5.0 and n0-dns-resolver 0.1.1, the versions in `Cargo.lock`, from the cargo registry; and iroh's documentation online. Nothing was sent to n0's relays or DNS service from this machine.

| Statement | Where |
|---|---|
| `Minimal` sets only the crypto provider; `N0` adds the pkarr publisher and resolver, DNS lookup and n0's relays | `iroh-1.5.0/src/endpoint/presets.rs` |
| `RelayMode` (`Disabled`, `Default`, `Staging`, `Custom`); n0's four production relays | `iroh-1.5.0/src/endpoint.rs`, `src/defaults.rs` |
| The pkarr record: signed with the endpoint's key, `AddrFilter::relay_only` by default, republished every 5 min and on change, TTL 30 s, `https://dns.iroh.link/pkarr`, no Mainline DHT | `iroh-1.5.0/src/address_lookup/pkarr.rs` |
| The DNS lookup asks for TXT `_iroh.<z32 key>.<origin>` through the endpoint's resolver | `iroh-1.5.0/src/address_lookup/dns.rs` |
| `MemoryLookup`; the Mainline DHT and mDNS lookups live in separate crates | `iroh-1.5.0/src/address_lookup.rs` |
| `connect` takes an `EndpointAddr` with a relay URL and no lookup service | `iroh-1.5.0/src/endpoint.rs` (`connect`, `connect_with_opts`) |
| `bind` returns before a relay is chosen; `online` waits for one | `iroh-1.5.0/src/endpoint.rs` (`online` and its documentation) |
| One home relay per endpoint, picked by latency, moved only when another is a third faster or the current one is gone | `iroh-1.5.0/src/net_report.rs` (`add_report_history_and_set_preferred_relay`), `src/socket/transports/relay/actor.rs` |
| Network report probes: HTTPS latency and captive portal on, configurable (`NetReportConfig`); QUIC address discovery to the relays | `iroh-1.5.0/src/net_report.rs`, `src/net_report/probes.rs` |
| The home relay is pinged every 15 s; QUIC heartbeat every 5 s, a path dropped after 15 s, at most 8 paths | `iroh-1.5.0/src/socket/transports/relay/actor.rs` (`PING_INTERVAL`), `src/socket.rs`, `src/endpoint/quic.rs` |
| Hole punching runs inside the connection (QUIC NAT traversal frames), started by the side that dialled; with no new address candidates, an attempt at most every 5 s | `iroh-1.5.0/src/socket/remote_map/remote_state.rs` (`HOLEPUNCH_ATTEMPTS_INTERVAL`, `trigger_holepunching`) |
| Which NAT pairs punch through; Strict pairs ignored "likely can't without port guessing"; network-switch tests | `iroh-1.5.0/tests/patchbay/nat.rs`, `tests/patchbay/switch-uplink.rs` |
| `IncomingAddr::Relay { url, endpoint_id }` before the handshake; `Incoming::ignore` sends nothing | `iroh-1.5.0/src/endpoint/connection.rs`; `noq-1.5.0/src/incoming.rs` |
| noq answers an unknown version (version negotiation) and a first packet with a connection ID under 8 bytes (a close) before any `Incoming` exists | `noq-proto-1.5.0/src/endpoint.rs` (`UnsupportedVersion`, `early_validate_first_packet`) |
| iroh registers a connection and adds its address candidates to it before the `after_handshake` hook runs | `iroh-1.5.0/src/endpoint/connection.rs` (`register_connection`, then the hook), `src/socket/remote_map/remote_state.rs` (`update_qnt_candidates`) |
| QUIC address discovery uses the endpoint's own QUIC socket | `iroh-1.5.0/src/socket.rs` (`qad_config`) |
| A relayed sender gets a mapped-address entry per (relay, key); iroh's mapped addresses are in `fd15:70a:510b::/48` | `iroh-1.5.0/src/socket.rs` (`relay_addrs`), `src/socket/mapped_addrs.rs` |
| Relay paths are kept open beside direct ones and idle out after 30 s; the network report runs every 20 to 26 s | `iroh-1.5.0/src/socket/remote_map/remote_state.rs`, `src/socket.rs` (`RELAY_PATH_MAX_IDLE_TIMEOUT`, `new_re_stun_timer`) |
| The relay buffers 512 packets per client | `iroh-relay-1.5.0/src/protos/relay.rs` (`PER_CLIENT_SEND_QUEUE_DEPTH`) |
| An older app ignores unknown fields in `homes.json` (no `deny_unknown_fields`) and refuses a newer `schema_version` | `crates/vesta-link/src/homes.rs` |
| The relay stamps each forwarded packet with the authenticated sender's key; clients prove their key with a signature at connection | `iroh-relay-1.5.0/src/server/client.rs` (`handle_frame_send_packet`), `src/protos/handshake.rs` |
| A relay drops packets for a key not connected to it; `EndpointGone` goes only to peers the leaving client had sent to; one active connection per key | `iroh-relay-1.5.0/src/server/clients.rs`, `src/protos/relay.rs` |
| Relay access control and per-client rate limits exist in the server | `iroh-relay-1.5.0/src/server.rs` (`AccessControl`, `ClientRateLimit`) |
| The TLS name is not sent (no SNI) since iroh 1.0.3 | `iroh-1.5.0/src/tls/name.rs` |
| DNS falls back to Cloudflare, Google and Quad9 by default (`FallbackMode::Deferred`); `Never` turns it off | `iroh-dns-1.5.0/src/dns.rs`, `n0-dns-resolver-0.1.1/src/public_resolvers.rs` |
| `network_change`: "some systems like android do not expose this functionality to native code" | `iroh-1.5.0/src/endpoint.rs` |
| `max_tls_tickets`, `clear_ip_transports`, `insert_relay`/`remove_relay` | `iroh-1.5.0/src/endpoint.rs` |
| Test relay on loopback with self-signed certificates; `insecure_skip_verify` gated behind `test-utils` | `iroh-1.5.0/src/test_utils.rs`, `iroh-relay-1.5.0/src/tls.rs` |
| Public relays "suitable for development and testing", "no uptime or performance guarantees", rate-limited ("variable"), not recommended for "production workloads"; run "for the latest major version" | docs.iroh.computer/concepts/relays, /add-a-relay, /about/release-policy; iroh.computer/pricing |
| "roughly 9 out of 10 network configurations allow a direct connection"; failures in "some corporate firewalls or cellular networks" | docs.iroh.computer/concepts/holepunching |
| Self-hosting a relay: a public IP and a DNS name, ACME built in, UDP 7842 for address discovery | docs.iroh.computer/add-a-relay, /about/faq |
| RFC 4787 REQ-1; RFC 6888 REQ-1, REQ-7, REQ-9 | rfc-editor.org/rfc/rfc4787, /rfc6888 |
| What the link does today: the hook, `from_home_network`, the per-source limits, refusing non-IP before the handshake, the deny set, relay-free endpoints, the 300 ms wait | `crates/vesta-link/src/host.rs`, `client.rs`, `payload.rs` (`is_home_network`) |

**Not verified, and said where used:**
- that a relay-started connection becomes direct on loopback in our tests;
- whether the home's address candidates actually leave before the hook's close (the order in the code says they can);
- how iOS treats dialing home-network addresses over mobile data;
- whether a relay's TCP connection survives Doze on a real tablet;
- macOS App Nap's effect on the desktop app;
- n0's actual rate limits.
