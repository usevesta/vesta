# Reaching the home away from home

Status: **design, revised after an adversarial review; for the owner's decisions. Only the plan's first pull request is built: the gate and the separate pools, which need no decision (`pairing.md`, "Implementation status"); a real home still has no relay.** Reaching the home away from home is the roadmap's v1.1, first line. This document is its first step: what to build and why, what it changes for an attacker, how it will be tested, and the order of the pull requests. **It changes nothing in how the link behaves today**: both ends still run with relays off and publish nothing ([`pairing.md`](pairing.md), "Connecting after pairing"). The owner's decisions are listed at the end, in the order they block the work ([Decisions for the owner](#decisions-for-the-owner)), followed by an adversarial review and its answers. Statements about iroh carry where they were verified: [Sources](#sources-what-was-verified-and-where).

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
Nothing is published. The home holds one connection to a relay, and only once an admin has switched on "Use it away from home". Each phone learns that relay from the home over the link while it is at home, and keeps it next to the addresses it already caches. Away, a phone dials the home's key through that relay. iroh then tries to punch a direct path, and the relay carries the traffic only when that fails. Before any handshake, the home drops whatever comes through a relay from a key that is not one of its current phones. Strangers never reach a handshake, and can never take the room the home network's own connections need. What iroh's QUIC layer still answers by itself, before VESTA sees anything, is stated plainly: someone with the home's key can tell whether it is online ([section 3](#3-what-changes-for-an-attacker)). Pairing stays impossible from outside on every path. At home nothing changes: the phone tries the home network first and contacts no relay while the home answers there.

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
- **n0's authenticated relays (Iroh Services):** access by token. A token shipped in an open-source app is not a secret. That is for a project-run relay to weigh ([decision 5](#decisions-for-the-owner)), not a way to find the home.

**What hiding buys, honestly.** n0 runs four public relays, so someone who has the home's key can try all four whether or not anything is published. Publishing nothing does not hide a home from someone who already has its key. What it removes is:
- a second service;
- a public, signed, timestamped record of when the home was last online;
- a log at n0 of when each phone looked its home up and from where;
- the home's key in clear text in DNS queries on whatever network a phone visits.

With a self-hosted relay, it hides the home as well.

**Recommendation: (b).** It costs one message on the link and a few bytes in `homes.json`. Every phone added after the change learns the relay when it joins (pairing is always at home). Phones added before the change learn it the next time they connect at home.

### Common to both: the home's endpoint once it is switched on
- **The relays:** `RelayMode::Custom` with the configured list: n0's four by default, or the household's own relay, which replaces them rather than adding to them. With the switch off it stays `RelayMode::Disabled`, as today.
- **Nothing is published or resolved:** no address lookup service (`clear_address_lookup`), so the home publishes nothing and resolves nothing.
- **DNS:**
  - The relays' host names are resolved by the system's resolver only.
  - iroh's DNS resolver falls back by default to Cloudflare, Google and Quad9 when every system resolver fails (`FallbackMode::Deferred`). The link sets `FallbackMode::Never`.
- **Probes:** iroh's network report sends HTTPS latency probes and a captive-portal check (`/generate_204`) to the relays in the list, and learns its public address from them (QUIC address discovery, UDP port 7842). It talks to the relays in its list and to no one else, so the defaults stay.
- **No port mapping:** iroh's port mapper (UPnP, NAT-PMP, PCP) is not compiled in (`default-features = false`) and stays out. It would open a port on the household's router by itself. Behind carrier-grade NAT it would only map the router's own outer address, which is itself behind the carrier's NAT, unless the carrier offers PCP. That is listed as a later option, not part of this design.
- **No waiting for the relay:** the home never waits for the relay to start. `bind` returns before a relay is chosen, and the link never calls `Endpoint::online`. A home with no internet starts and serves its phones at home as it does now.
- **Pairing stays relay-free:** the phone's pairing endpoint keeps `RelayMode::Disabled`, and the QR code keeps home-network addresses only, never a relay.

## 2. On by default, or switched on by an admin

| | On by default | An admin switches it on ("Use it away from home") |
|---|---|---|
| The household | Phones work away from home from the first day, with nothing to choose | One question, asked once at the end of the first run ("Use your home away from home?", two equal buttons) and kept in Settings. Until someone says yes, a phone away says the home can only be used at home, and on an admin's phone how to turn it on |
| What leaves the home | From the first start: a connection to a relay held 24 hours a day (the operator sees the home's public address, and when its power or internet goes), the relays' host names in DNS, and the network report's probes | Nothing, until an admin decides. Off again: the connection is dropped at once |
| Who can reach it | Anyone with the home's key can send to it through a relay. No stranger reaches a handshake, but they can tell whether the home is online, from the first day | Nobody from outside until it is on |
| The dependency | Every home runs on a service n0 describes as "suitable for development and testing" ([decision 5](#decisions-for-the-owner)) | The same, but chosen |
| `AGENTS.md` | Meets the appliance promise; bends "secure by default" | Meets "secure by default"; costs one tap of the appliance promise |

**Recommendation: an admin switches it on, offered once at the end of the first run.** The installer, or whoever finishes setting up, gets the question at the moment the home is ready to use, with one sentence saying what it means. "Not now" leaves the home exactly as it is today. The cost: a home whose setter-up says "Not now" stays home-only until an admin finds the switch, and the phone says how to find it. A guest's phone is a separate question ([decision 3](#decisions-for-the-owner)).

**What the household sees either way** is in [section 5](#what-the-person-sees). On the panel the switch reads:
- **en:** "Use it away from home". "Phones added to this home can use it from anywhere with internet. When a phone can't reach your home directly, a service on the internet passes its messages along. It can't read them, but it can see when your home and your phones are online."
- **es:** "Usar fuera de casa". "Los móviles añadidos a esta casa pueden usarla desde cualquier sitio con internet. Cuando un móvil no puede llegar directamente a tu casa, un servicio en internet le hace llegar los mensajes. No puede leerlos, pero sí ve cuándo están conectados tu casa y tus móviles."

**Changing it** is a setting: on the panel it takes the settings PIN, and from a phone it is for admins, like the other settings.
- **Only the endpoint is rebuilt.** The list of phones, the in-memory removals not yet saved, and everything else the link holds stay as they are. Phones connected at that moment reconnect within seconds.
- **Switching it off:**
  - The home first tells its connected phones that it has no relay any more.
  - Phones that were not connected keep trying the relay where the home no longer is, until they next connect at home, so that relay keeps seeing their key and address. Their attempts through a relay that has not answered for an hour back off to once every 10 minutes.

## 3. What changes for an attacker

Today the home is reachable only from the home network: the router stands between it and the internet, and anything that does not arrive over IP is refused before the handshake. Once it is switched on, anyone who knows the home's key can put packets in front of it through any relay it may be on. The threat model's rows are extended in [`pairing.md`](pairing.md) ("Threat model"); this section is the reasoning behind them.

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
   - This is needed because turning relays on also opens the home's port toward the internet. iroh learns its public address through the link's own socket (QUIC address discovery with the relays), which makes the router, or the carrier's NAT, map that port. Behind a NAT that filters by endpoint only (which RFC 6888 recommends for carrier NAT), or on IPv6 without a firewall, anyone who learns that address can send to the port.
   - With one shared pool, eight IPv6 /64 networks could hold all 64 handshakes, stalling each for 5 s, and keep phones out at home.
5. **Anything else** (iroh's custom transports, or an address that maps to nothing, which iroh reports as an IP in its own `fd15:70a:510b::/48` range): ignored. That range must never count as the home network, although it is unique-local.
6. **The gate reads a copy of the phones' keys** kept for it, not the home's lock, so a flood does not slow the hook or the panel.

Two smaller changes to the hook, also in the first pull request:
- **Address before window state.** For `vesta/pair/1` the hook checks the address before it checks whether a window is open. Today it checks the window first, so someone reaching the port from the internet could tell when "Add a phone" is open.
- **Guests' paths** (if guests are for use at home only, [decision 3](#decisions-for-the-owner)): a guest's connection must be on the home network too, and the home closes it once none of its paths is on the home network any more. iroh adds and drops paths after the hook, and a guest at home receives the home's public address among the candidates. A path elsewhere next to one at home is no reason to cut: iroh tries every address it knows, and cutting then would throw guests at home off and back on in a loop (the code review found that; see below). **Not seen:** QUIC lets a client move a path to a new address (migration), iroh keeps the path's old address in view, and iroh 1.5 cannot turn migration off on the home's side. A modified phone could keep a guest's connection made at home going from away, until it ends. The same limit applies to telling a request "from away" for sensitive commands. To be raised upstream.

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
| A relayed path that later becomes direct | A pairing connection can never start relayed (first row). The hook checks the paths at the end of the handshake, and a path iroh adds later is not checked again. Only a phone that was on the home network at the handshake gets that far, and its pairing endpoint has no relay to add |
| A sender that looks like the home network | Some mobile carriers number phones in `10.0.0.0/8`. A phone on the same carrier as the home could arrive with a private address, if that carrier routes its private addresses between customers and the home's router has a port mapped toward the home (address discovery maps one). It would still need the code on the panel's screen (128 bits, rotating every 30 s, the window open). Possible in v1 only with a port forwarded by hand; recorded, not fixed |

### What else changes
- **A removed phone** keeps the home's key, the lookup secret, the relay list and the home's public address from its last direct path. Through a relay it is ignored; it can still tell whether the home is online ([above](#what-the-gate-cannot-stop-yet)). Directly, it is where anyone who knows the home's public address is: the internet pool, and a handshake the hook refuses, after iroh has sent it the home's address candidates.
- **A copied phone key** (the phone stolen unlocked, or malware with root, which is out of scope) works from anywhere until the phone is removed, no longer only on the home network. This is the largest change. Removal works at once, wherever the phone is. To keep the damage within reach:
  - **Admins are told** the first time each phone uses the home from away. This is part of the fourth pull request, not a later hardening.
  - **Sensitive commands** (unlock; open a door, gate or garage) are for the owner to rule on away from home ([decision 4](#decisions-for-the-owner)). Until the hardware-bound confirmation of `pairing.md`'s Planned hardening exists, the biometric check is the app's word, and a copied key does without it. The home can tell a request that came from away: the connection's path in use is not a home-network address. So it can refuse those commands from away, per request, with the same check it uses for the role.
- **A stolen wall tablet** (the home's secret key) can pass for the home from anywhere, not only on the home network. A relay keeps one connection per key and the newest wins (`SameEndpointIdConnected`), so the thief also pushes the real home off its relay while connected. Phones still get only data from a home, never HTML or JavaScript. The answer is the one `pairing.md` gives: the home set up again, and "Replace <home>" (v1.1).
- **A fake home** (a malicious QR sticker) can give the phone a relay of its own. That relay then sees the phone's public address whenever the fake home is the one on screen and the phone is away. The phone accepts only `https` relay URLs with a plain host name, at most 4 of them, and dials them only for the home on screen.
- **What the home's relay connection reveals while it is held:**
  - **To the relay operator:** the home's key and public address, all the time, and so when its power or internet goes. Each phone's key for this home and its public address (a rough location). How long each of its connections lasts: iroh keeps the relay path open beside a direct one (a relay path is dropped after 30 s of silence, and iroh keeps it alive). Its traffic's timing and size while it is relayed.
  - **To the home's internet provider:** a long-lived TLS connection to a relay host name, and on direct paths the phones' public addresses.
  - **To any network on the way:** the protocol name in QUIC's first packets (`vesta/api/1`).
  - **Nothing about what is said.**
  - **The home's own records:** the home never stores or logs a phone's public address.
- **Phones away no longer knock on private addresses.** Today every attempt also sends to the home's cached home-network addresses, on whatever network the phone is on, including a carrier's `10.0.0.0/8`. A packet to the same private address and port, on every network, marks the phone. The home-network attempt now runs only on Wi-Fi or Ethernet ([section 5](#5-the-phones-side)).
- **A relay can link homes that share a phone** only by address and time: each home has its own key on the phone, and one home is active at a time. A phone that switches homes within a minute shows two keys from one address.

## 4. The home's side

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

**Back home:** once a plan-B connection's path in use is a home-network address, the phone makes a home-network connection, then closes the plan-B one **and its endpoint**. The relay then stops hearing from it, and the home is used the way it is at home.

**Where the home answered:** today the phone saves the addresses where the home answered once, right after connecting (`upstream.rs`, `client.rs` `remote_addrs`). A connection that starts through the relay has no home-network path at that moment, and gains one later by hole punching. So the phone watches its connection's paths and saves a home-network path whenever one comes into use.

**The wait for a refusal:** after connecting, the phone waits 300 ms for a close from the home before calling the connection usable (`client.rs`). Over plan B that wait grows with the path's measured round trip. A refusal that does come over plan B (the phone already has 4 connections, or was removed at that very moment) is then told apart from a usable connection, instead of failing on the first request.

**Looking the home up on the network** (multicast DNS), now that being away is normal:
- **Never on mobile data:** the phone looks up only while the system says it is on Wi-Fi or Ethernet (Android: `NetworkCapabilities`; iOS: `NWPathMonitor`). Looking up on mobile data finds nothing anyway.
- **Not while a connection through plan B lasts:** inside it, iroh's NAT traversal hands the phone the home's current addresses, home-network ones included, and the phone saves the home-network one when it comes into use (above). A home that changed address while the phone is at home is found that way, when the home has internet.
- **Alongside plan B, not after it.** On Wi-Fi, when the cached addresses fail, the lookup runs at the same time as the plan-B attempt. A home whose internet is down and whose address has changed must be found by name at once, not after a relay attempt times out (`AGENTS.md`, rule 7).
  - The cost: someone on a café's Wi-Fi sees the phone ask for the name once when it joins that Wi-Fi.
  - After that, while plan B reaches the home, there are no more lookups. While it does not, at most once a minute, as today.
- **With the switch off, as today but never on mobile data.** Holding lookups back on Wi-Fi networks where the home was never reached needs a network's identity: its name needs location permission on both systems, so this is not proposed.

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
| Cannot reach the home, and the home is for use at home only (the switch is off; the phone knows because the home gave it no relay) | "Can't reach {{name}} right now". "This phone keeps trying. {{name}} can only be used at home, on its Wi-Fi." On an admin's phone, also: "To use it from anywhere, turn on Use it away from home in the wall panel's Settings." | "Ahora mismo no se puede conectar con {{name}}". "Este móvil lo sigue intentando. {{name}} solo se puede usar en casa, con su wifi." En el móvil de un administrador, también: "Para usar {{name}} desde cualquier sitio, activa Usar fuera de casa en los ajustes de la pantalla." |
| A guest's phone away, if guests are for use at home only ([decision 3](#decisions-for-the-owner)) | "As a guest, you can use {{name}} only when you're there, on its Wi-Fi." | "Como invitado, solo puedes usar {{name}} cuando estás allí, con su wifi." |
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
- **Sensitive commands from away**, if the owner rules them out ([decision 4](#decisions-for-the-owner)): the door stays shut from the street. The phone says so on the button, and the person uses their key.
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
12. **Relayed, then direct:** a connection that starts relayed becomes direct on loopback, and the phone then saves the home-network path. Expected, since iroh's own tests do it; to be seen.
13. **Back home:** once a home-network path is in use, the phone closes its plan-B connection and its endpoint (the test relay sees the phone's key leave).
14. **Lookups:** none while the platform says mobile data (the network kind injected), and none while a plan-B connection lasts. On mobile data, no packet goes to a cached home-network address.
15. **0-RTT:** the phone's plan-B endpoint keeps no TLS tickets, and a second connection sends no early data.

**By the owner, for real.** A real iPhone on mobile data, against `vesta-hubd --home` on a Mac at home:
- the hub on a spare port (not 18450, 18620 or 8080);
- the Mac kept awake (`caffeinate`), in a home behind carrier-grade NAT (the case to measure);
- n0's public relays (or the relay chosen in decision 5).

The run must show, and write down:
1. **The switch off:** the Mac's hub holds no connection outside the home network (`lsof -i -n -P` on the process: the link's UDP sockets and multicast DNS only). On mobile data the iPhone says the home can only be used at home, and on the admin's phone how to turn it on.
2. **The switch on:**
   - the hub holds one TLS connection, to one relay of the list;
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
10. **The switch turned off while the iPhone is away:** within seconds the iPhone says the home is for use at home, and the Mac's relay connection is gone.
11. **The relays made unreachable from the Mac** (its firewall): at home the iPhone keeps working; away it says it cannot reach the home, in the words above.
12. **iOS on mobile data:**
    - whether iOS asks its Local Network question or blocks anything;
    - after a minute in the background, the seconds until the panel is live again.
13. **The Android tablet, when there is one:** a night in Doze with the screen off, counting relay reconnections in the log, and a phone on mobile data reaching it in the morning.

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

2. **A home that can be reached away (library, off by default).**
   - `LinkOptions::away` (relays, or none).
   - The endpoint as in [section 1](#common-to-both-the-homes-endpoint-once-it-is-switched-on).
   - The home tells its phones its relays: in `PairResponse` (optional, so older phones ignore it), and after every connection and on change, on a one-way stream the home opens.
   - An optional field in `homes.json` version 2.
   - Switching rebuilds the endpoint only.
   - **For a household:** nothing uses it yet.
   - **Tests:** CI tests 9 to 11.
   - **Needs the owner:** decision 1.

3. **The phone: home network first, plan B after.**
   - The head start, and the home network tried on Wi-Fi or Ethernet only.
   - The plan-B endpoint while needed, with no tickets and no public DNS.
   - Network changes, back home (the endpoint closed), saving paths as they come into use.
   - The wait for a refusal.
   - Lookups alongside plan B and never on mobile data.
   - Attempts through a relay that has not answered for an hour backed off to once every 10 minutes.
   - "The long way" in `LinkState`.
   - **Tests:** CI tests 1, 12 to 15.
   - **Needs the owner:** decision 1.

4. **The switch and the words.**
   - The home's setting (admin-only, PIN on the panel) and the first run's question.
   - Guests' and sensitive commands' rules from away, as decided.
   - Admins told of each phone's first use from away.
   - The phone's sentences in English and Spanish.
   - `vesta-hubd`: a setting in the home's folder, and the self-hosted relay as a command-line option for now.
   - The app with the hub.
   - `network_change` from Android's callbacks (tablet and phone), and `NWPathMonitor` on iOS.
   - **Tests:** CI test 5, web unit tests, end-to-end against `vesta-hubd`, `apps/tauri` unit tests.
   - **Needs the owner:** decisions 2, 3, 4 and 6.

5. **The real test** above, with its numbers written into this document, and the fixes it calls for.
   - **Tests:** by hand.
   - **Needs the owner:** decision 5, before a release.

**Merging without the owner:**
- Pull request 1 can be merged without any decision. It only tightens what the home accepts, and it is needed whatever is decided.
- Pull requests 2 and 3 need only decision 1, and change nothing for a household until 4 switches them on.

**Upstream, at iroh:** four requests, none blocking:
- a filter before QUIC for relayed packets from senders the application does not list;
- address candidates sent only once the hook accepts;
- the per-key entries freed;
- turning migration off on the home's side, or an event when a path migrates.

## Decisions for the owner
In the order they block the work.

1. **How a phone that is away finds its home** (blocks pull requests 2 and 3).
   - **Recommendation:** (b), publish nothing; phones learn the home's relay at home.
   - **Cost:** a phone that has not connected at home since the change cannot reach the home away until it does once. A self-hosted relay moved while phones are away strands them until they are home.
   - **The alternative, (a):** relay changes are handled for free, but n0's DNS service then holds a public, timestamped record of the home and a log of its phones' lookups. It needs a second service to self-host, and (b)'s cache anyway.
2. **On by default, or switched on by an admin** (blocks pull request 4).
   - **Recommendation:** an admin switches it on, offered once at the end of the first run.
   - **Cost:** one question for the setter-up. A home where nobody says yes stays home-only, and its phones say how to change that.
   - **On by default costs:** every home holds a connection to n0 from its first start, and can be sent to by anyone with its key, before anyone chose it.
3. **Guests away from home** (blocks pull request 4, and the gate's rule for guests).
   - **Recommendation:** guests at home only, members and admins anywhere.
   - **Cost:** a guest who stays for a week cannot check the home from the street. Guests have no sensitive commands anyway.
   - **The alternative:** every phone anywhere, which widens what a guest's lost phone can do, until its end time.
   - **How it is enforced:** not only by the relay gate. A guest's connection must be on the home network, and is closed once no path at home is left ([section 3](#the-gate-before-the-handshake-new-and-required)). Built both ways (`GuestReach`), default at home only. A modified phone can get around it by QUIC migration until iroh lets the home turn that off.
4. **Sensitive commands away from home: unlock, and open a door, gate or garage** (blocks pull request 4).
   - **Recommendation:** at home only, until the hardware-bound confirmation in `pairing.md`'s Planned hardening exists. An admin can allow them from away for the home, from Settings with the PIN.
   - **Cost:** opening the gate for a delivery from the office does not work out of the box. The phone says so on the button.
   - **Allowing them from away:** a stolen unlocked phone, or a copied key, opens the door from anywhere until it is removed. The biometric check is the app's word, not the home's.
5. **Who runs the relay a household uses by default** (blocks a release, not the code).
   - `AGENTS.md` names n0's public relays as the default. n0's own documentation says they are "suitable for development and testing" and recommends against "production workloads". They are rate-limited by amounts it does not publish, with "no uptime or performance guarantees", and n0 says it runs them "for the latest major version" of iroh.
   - **Recommendation:** n0's public relays for development and the owner's test, and a decision before the first release, with the real test's numbers. The options:
     - stay on them;
     - a relay run by the project (a host, a domain, a monthly bill for the maintainers, and the project then sees what n0 would);
     - n0's paid relays (an account for the project; its token in the app would not be secret);
     - only a household's own relay.
   - The self-hosted relay setting is built either way.
6. **The words** (blocks pull request 4).
   - **Recommendation:** the sentences in [section 2](#2-on-by-default-or-switched-on-by-an-admin) and [section 5](#what-the-person-sees).
   - **Cost:** the setting's sentence says plainly that a service on the internet sees when the home and its phones are online, which some households will find off-putting. Saying less would not be honest.

Not asked, decided here (say if not):
- iroh's port mapper stays out;
- a household's own relay replaces n0's rather than adding to them;
- a home's relay list is at most 4;
- admins are told the first time each phone uses the home from away (pull request 4).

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
| 7 | **Rule 8:** sensitive commands from anywhere with a copied key are not discussed, and telling admins of a first use from away should not be deferred | **Agreed.** New [decision 4](#decisions-for-the-owner) (recommended: at home only until hardware-bound confirmation exists). The notice to admins moved into pull request 4 |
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
