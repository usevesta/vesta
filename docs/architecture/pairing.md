# Pairing & the Secure Link

Status: **design, revised after an adversarial review; partly implemented.** `crates/vesta-link` implements pairing with the QR code, the list of phones and the authenticated connection on the home network (v1); `crates/vesta-hub` serves its API on that connection with each phone's role; on the phone's side, `vesta-link` keeps the list of homes and runs the local proxy the app's WebView talks to; when a home's address or port changes, its phones find it again on the home network by a multicast DNS name derived from a per-home secret. The phone's app (`apps/tauri` built without `hub`) scans the code, keeps its key in the OS keystore where it can, and shows the home through that proxy (Android and a computer; iOS not built). What exists, what does not, and where the code differs from this design is listed under [Implementation status](#implementation-status). Away from home is v1.1.

This document specifies how a phone or tablet becomes a trusted client of a home ("Add a phone"), how it reaches the Hub afterwards, and what an attacker can and cannot do. How the UI and API are served on each device (one-time login code + `HttpOnly` cookie) is covered in [`local-session.md`](local-session.md); this document covers everything between devices.

## Goals
1. **Being in the home is required, but not enough.** A phone joins only by scanning a QR code shown on the wall panel, and adding anyone who is not a time-limited guest needs the approval of an existing admin.
2. **Nothing to type, nothing to understand.** No accounts, passwords, IPs, ports or Wi-Fi settings. The UI says "Add a phone" / "Añadir un móvil".
3. **Mutual authentication on every connection**, by public keys. No shared passwords that can leak.
4. **No new crypto.** iroh (QUIC + TLS 1.3 with raw public keys, RFC 7250) for transport and authentication; the OS CSPRNG for secrets; standard HMAC where a derived value is needed.
5. **Works offline.** At home, pairing and control need no internet and no third-party service.
6. **Revocable and visible.** Every addition is announced to the admins with a one-tap "Remove". Removal takes effect immediately.

## Identities
| Key | Where it lives | Notes |
|---|---|---|
| **Hub key** (Ed25519, iroh `SecretKey`) | Hub data dir, file mode `0600`. On Android: app-private storage encrypted with an Android Keystore key, excluded from Auto Backup (`dataExtractionRules`). | Its public key (iroh `EndpointId`) **is the home's address**. Generated on first start. Treated as **semi-secret**: only paired devices should know it (see threat model). On the home network it is not secret at all: any device there can learn it from the hub with one connection attempt (see [Implementation status](#implementation-status)). |
| **Client key**, one **per home** (Ed25519) | Encrypted at rest with a key held by the OS keystore: iOS Keychain (`…ThisDeviceOnly`); macOS data-protection keychain (needs a signed app + entitlement); Android Keystore (excluded from backup); Windows DPAPI; Linux Secret Service, falling back to a `0600` file when there is none (headless). | Separate keys per home, so two homes cannot tell they share a phone. Never transmitted. |

Honest limits:
- iroh signs TLS handshakes with the raw Ed25519 key, so the key is in memory while the app runs. Hardware keystores (the Secure Enclave only does P-256) protect it at rest only.
- DPAPI and Secret Service protect against other users and offline disk theft, not against other processes of the same user.
- When a keystore key is lost (restore to a new phone, factory reset), the encrypted file is useless. The app must say "Add this phone again", never fail obscurely.
- Losing the **hub** key means every phone has to be added again. This is why hub key backup is in the v1.x plan, not "later".

## Roles
| Role | UI (en / es) | Can |
|---|---|---|
| Admin | "Can change settings" / "Puede cambiar ajustes" (option on a household member) | Everything, including adding and removing phones and editing screens |
| Member | "Someone who lives here" / "Alguien de casa" | Use everything, including doors (with confirmation); no settings |
| Guest | "Guest until…" / "Invitado hasta…" | Only what the admin allowed, until the expiry (as built: everything except sensitive commands and settings; see [Implementation status](#implementation-status)) |

- The role is **looked up on every request**, never cached per connection.
- Changing or removing a role closes that client's open connections, so a WebSocket cannot outlive a demotion.
- Expiry uses wall-clock time from the network. If the hub has no trustworthy time (no network, no hardware clock), guests count as expired.

## Pairing with a QR code

```
 Wall panel (Hub)                                   Phone (new client)
 ────────────────                                   ──────────────────
 "Add a phone" → pick who it is for
 Member/Admin: needs the settings PIN or approval
   on an existing admin phone (Guests: no approval)
 Opens a pairing window while this screen is open
 (max 10 min). Secret S (128 bit) rotates every
 ~30 s; the current and previous S are accepted.
 Starts announcing itself on the home network.
 Shows QR = { hub EndpointId, S, LAN address hints }
                          ── camera ──▶            Scans QR (system camera or in-app)
                                                   Creates a client key for this home
                ◀── iroh connect, ALPN vesta/pair/1, direct path only ──
 TLS 1.3: the phone verifies the hub key from the QR;
 the hub learns the phone's EndpointId
                ◀── PairRequest { S, suggested name } ──
 Window open? S current or previous? (constant time)
 Marks S as used (kept until it expires)
 Stores client { EndpointId, name, role, expiry }
                ── PairResponse { home id, home name, role } ──▶
 Panel: "<name> added · Undo"                      Phone: "<home name> is ready"
 All admin phones: "<name> was added · Remove"
```

### Why this is safe
- **The QR authenticates the hub to the phone.** The phone only talks to the key printed in the QR, so a fake hub on the network cannot intercept the pairing.
- **S authenticates the phone to the hub.** Only someone looking at the panel now knows it, and it travels only inside the TLS channel to the verified hub key, so it cannot be phished or sniffed.
- **The role comes from the hub.** It is fixed when the window is opened, so the phone cannot ask for more.

### Window rules
- `vesta/pair/1` is accepted **only while a window is open**. At other times the connection is closed right after the handshake.
- **Direct path only:** a pairing over a relay is refused, so a photo of the QR is useless away from the home network. In v1 relays are disabled anyway; in v1.1 the hub checks the connection's selected path. (As built, v1 also requires a home-network address at the other end: a direct path alone can come from the internet.)
- **No failure counter for the QR.** S cannot be guessed, and a counter would let anyone who knows the hub's address block "Add a phone" by sending junk. Instead there is one global rate limit on unknown keys. (As built there is no shared limit at all, for the same reason: see [Implementation status](#implementation-status).)
- **A used S answers loudly.** If a second phone presents an S that was already used, the panel and that phone both say "Someone else used this code", and the panel offers to remove the phone that used it. A photographed QR cannot win silently.
- **0-RTT is never used.** `PairRequest` and commands are never accepted as QUIC early data: the hub never calls `into_0rtt`, and a test asserts it. (iroh always allows early data at the TLS layer; see [Implementation status](#implementation-status) for what the guarantee rests on.)

### Device name
The phone suggests a name. Since iOS 16 that is usually just "iPhone", so the panel asks for a friendly name right after adding ("Whose phone is this?"). The name is a label, never a security check.

### QR payload
The QR carries a link, so the phone's system camera opens the app directly:

```
https://<pairing domain>/p#<base64url(payload)>
```

- `payload` = `version (1 byte) ‖ hub EndpointId (32 bytes) ‖ secret (16 bytes) ‖ LAN address hints`. Binary keeps the QR small and easy to scan from a wall-mounted screen.
  - `version` is `1`. A hint is `4 ‖ IPv4 (4 bytes) ‖ port (2 bytes, big endian)` or `6 ‖ IPv6 (16 bytes) ‖ port (2 bytes, big endian)`; at most 8 hints, home-network IPv4 addresses first. Decoding is strict: an unknown version or hint kind, a truncated or trailing byte, or port 0 is refused.
  - The payload is base64url without padding. The default pairing domain is `pair.usevesta.com` (`DEFAULT_PAIRING_DOMAIN`, configurable per hub). The phone does not check the domain: it is not a security boundary.
- The part after `#` is never sent to a server, but scripts on the page could read it. So the page at the pairing domain is **static HTML with `Content-Security-Policy: script-src 'none'`**, and only explains how to install VESTA.
- The domain is a project-controlled static site (a GitHub Pages subdomain works). It is a convenience for opening the app, not a dependency: the app can scan the QR itself.
- Because S rotates while the screen is open, someone who leaves to install the app first can come back and scan again.

### Phones or computers without a camera
**There is no numeric code.** An admin sends an **invite link** from their phone through any messenger. The link carries the hub key and a single-use secret limited to the role the admin picked. The admin approves the first connection with one tap ("<name> wants to join · Allow").

## Connecting after pairing
- **Transport:** an iroh connection from the client's per-home key to the hub's EndpointId, ALPN `vesta/api/1`. The hub accepts it only if the remote EndpointId belongs to a paired client that has not expired. The check runs in iroh's `after_handshake` hook. Unknown keys are closed right after the handshake, under the global rate limit for unknown keys.
- **Endpoint configuration:**
  - v1 uses the `Minimal` preset with `RelayMode::Disabled` and no DNS/pkarr publishing. **Nothing leaves the home network.**
  - v1.1 enables relays and the hub's relay-only pkarr record. **Clients never publish.**
  - Client endpoints are created per home and only while needed, so a relay cannot link homes that share a phone.
- **Finding the hub on the home network:**
  1. Cached addresses from the last connection, plus the QR's address hints.
  2. If those fail (the hub's IP changed): a multicast DNS lookup for a **per-home service name derived with HMAC from a secret given at pairing**. A LAN scan then shows "some device", never "a VESTA hub with key X". On iOS this needs the multicast entitlement and goes through Bonjour (`NWBrowser`) in the Swift plugin, feeding iroh's in-memory address lookup. Android needs a `MulticastLock`. (As built: [Finding the home again](#finding-the-home-again-on-the-home-network).)
  - The OS will ask for "Local Network" permission (iOS 14+, macOS 15+). The app explains why in plain words before the prompt. If the person says no, the app shows a clear way to fix it.
- **Away from home (v1.1):** iroh DNS/pkarr lookup and relays. iroh tries to hole-punch a direct path; the relay is plan B.
- **What flows inside:** plain HTTP/1.1 and WebSocket, one QUIC bidirectional stream per proxied TCP connection, no custom RPC.
  - **Hub:** each stream is served by hyper (`http1` with upgrades) running the same Axum router, with an `Identity { client EndpointId }` from the authenticated connection. The role is resolved per request. The hub's Host/Origin guard is meant for its own loopback listener, not for tunnelled streams, so authorization never relies on it. `max_concurrent_bidi_streams` is sized for a WebView's keep-alive connections.
  - **Phone:** the `vesta-link` local proxy is a small reverse proxy, not a byte pipe. It **serves the bundled UI itself** and forwards only `/api/*`. It checks the session cookie, the exact `Origin` (port included) and `Host` on every request, including WebSocket upgrades. Then it strips the cookie and forwards the request through the tunnel.
  - **The frontend is byte-for-byte the same on every device.** No HTML or JavaScript supplied by a hub ever runs in the WebView.
- **Multiple homes:** one proxy origin and **one active home at a time**. Switching homes re-targets the proxy and issues a new session. Cookies ignore ports (RFC 6265 §8.5), so separate `127.0.0.1` ports would not keep homes apart anyway.
- **Tauri IPC** is never granted to a `127.0.0.1` origin by pattern. At most the shell grants it to the exact origin it created at runtime, with only the app's own commands. Navigation to any other origin is blocked.
- **Authorization** happens in one place in the hub, from `Identity` and the current role. Sensitive commands also require `confirmed: true` (see `capabilities.md`). On mobile they also require a biometric check in the app.

## Removing a phone
- Removing a phone from the panel or from an admin phone deletes it from the hub's client list and immediately closes its connections. Its next attempt is refused, and the app shows "This phone was removed from <home name>".
- Removing or renaming the phone of someone who lives here (a member or an admin) takes the settings PIN, like adding one: otherwise anyone at the panel could remove every admin phone. A guest's phone needs none. "Undo" right after adding a phone does not ask again: the panel reuses the PIN typed in that flow, for the phones it let in only.
- A guest's access ends at its expiry the same way.
- "Remove this home" on the phone deletes its key and entry locally.

## Data at rest
| Where | Contents |
|---|---|
| Hub `clients.json` | `schema_version`, an opaque `home_id`, and per client: an opaque id (what the API shows), EndpointId, name, role, created/expires/last-seen. Public keys only. Written atomically, mode `0600`. |
| Hub `identity.key` | Hub secret key (see Identities). |
| Hub `clients.lock` | Empty. Locked by the running hub so a second one cannot use the same directory. |
| Hub `link.json` | `schema_version` and the port the link listened on, so the next start listens on the same one. Written atomically, mode `0600`. |
| Hub `lookup.key` | The lookup secret: 32 random bytes the home's multicast DNS name is derived from, given to each phone when it is added. Made on first start, kept for the life of the home. Written atomically, mode `0600`; never logged. |
| Hub `settings-pin.json` | `schema_version` 2: the Argon2id hash of the settings PIN (salt and parameters, never the PIN), the wrong PINs in a row and when their lock ends. Written atomically and fsynced, mode `0600`, before every answer to a PIN. Version 1 files (the hash alone) are still read. |
| Hub `DEVELOPMENT-ONLY` | Present only in a folder `vesta-hubd --dev --data-dir` used (sign-in off): a hub with sign-in on refuses that folder. |
| Phone | Per-home key in the keystore; per-home entry (hub EndpointId, name, role, cached addresses, mDNS name secret: the home's lookup secret). As built the entries are `homes.json`, `schema_version` 2, mode `0600`; version 1 files (no secrets) are still read. Where they are on each platform: [The phone's app](#the-phones-app). |

Pairing secrets live only in memory, and only while a window is open.

## Threat model
| Who | Can | Cannot |
|---|---|---|
| Someone on the home Wi-Fi (guest, compromised gadget) | See encrypted QUIC traffic. See that some device answers multicast DNS under a random-looking 15-letter name, and that it is the same device tomorrow (as its MAC address and its port already tell). Answer for that name with wrong addresses: a phone's lookup then fails or takes longer. Spot a pairing window while one is open. | Reach the API (loopback only; the tunnel requires a paired key). Learn or replay pairing secrets. Pair from outside the home network. Tell from the name what product, which home or which key it is. Make a phone talk to another endpoint, or tell it that it was removed, by answering for its home's name (the home's key is checked on every connection). |
| Anyone who learned the hub's EndpointId (e.g. a removed phone) | Probably learn the home's LAN and public IP candidates: iroh shares address candidates before the `after_handshake` hook rejects the key. Check whether the home is online. A removed phone also keeps the lookup secret, so on the home network it can find the home's current address by name. | Get past `after_handshake` without a paired key. Block pairing (no failure counter). |
| Someone on another network a phone visits (a café, an office) | See the phone ask for its home's name while the app runs and the home does not answer (at most once a minute; in v1, whenever the phone is away from home), and recognise the same phone when it asks again, there or on another network they watch | Tell which home it is or where it is, or reach it: the name says nothing about the home, and multicast DNS never leaves a network |
| Anyone on the internet without the EndpointId | Nothing specific to VESTA | Find the home: the key is not published anywhere in v1. In v1.1 only a relay URL is published. |
| Relay / DNS operator (v1.1; number 0 by default, self-hostable) | See which keys talk, when, and how much. See the hub's IP while it holds its relay connection, and clients' IPs. | Read or alter any traffic (end-to-end encrypted to the peers' keys). |
| Another app on the same phone or tablet | Connect to `127.0.0.1` ports | Use the API without the session cookie that only the app's WebView holds. Get past the proxy's Origin/Host/cookie checks. |
| Someone who can touch the panel (visitor, babysitter) | Add a time-limited **guest** phone (at most 31 days); every admin is notified. Rename or remove guests. In a home with no phones of people who live here yet (the installer's first step), choose its first settings PIN; every admin present is told. Guess the PIN: 5 tries, then one try per 30 s, 1 min, 2 min, … up to one an hour (about 7 months on average for 4 digits) | Add, rename or remove a member or admin without the settings PIN (or, in v1.1, an admin's approval). Choose or reset the PIN once the home has people in it, even when its file is lost, damaged or from a newer version: the PIN then fails closed and only the owner, with the hub's storage, can clear it. Get fresh guesses by restarting the panel or cutting its power: the count is saved before each guess is checked. Stay hidden: every addition, and every PIN chosen or changed, is announced. |
| A visitor who photographs the QR | Try to use it from inside the home network | Use it from elsewhere (direct path only). Use it silently: a used code reveals the race on both screens. |
| Thief of a phone | Use the app if the phone is unlocked and the app is open | Open doors without the biometric check. Keep access after removal. |
| Thief of the wall tablet | Impersonate the home to its phones with the stolen hub key | Stay trusted after the home is set up again: re-adding a phone to the new hub offers "Replace <home>", which deletes the old entry. |
| Malicious QR sticker | Make a phone add a fake "home" | Control the real home, learn its keys (per-home client keys), or run code in the app (no hub-supplied HTML/JS, one active home). |

Out of scope for now: a compromised hub OS, malware with root on the phone. Someone who can write the hub's data folder (a shell on the headless box, root on the tablet) can do anything, including clearing the settings PIN; that is also how the owner recovers a forgotten one (see [Implementation status](#implementation-status)).

## Planned hardening
- **Hardware-bound confirmation for sensitive commands.** At pairing, the app also registers a P-256 key held by the Secure Enclave or StrongBox and bound to biometrics. Opening a door then needs a signature over the command and a fresh hub challenge. The hub verifies that the biometric check happened instead of trusting the app.
- **Signed hub-key rotation** pushed to current phones. This limits the damage of a leaked EndpointId and is also the base for "move to new hardware".
- **Delay address candidates until the hook accepts:** to be raised with iroh upstream (see the EndpointId row of the threat model).
- **A new lookup secret when a phone is removed**, handed to the remaining phones over the link, so a removed phone can no longer recognise the home's name.
- **Look the home up only where it can be:** let the app hold back lookups on networks that are clearly not home (mobile data, a network the home was never reached on), so a phone away from home does not ask for its home's name.
- **Self-hosted relay** setting.

## Implementation status

`crates/vesta-link` (features `hub` and `client`; iroh 1.5 built with `default-features = false, features = ["tls-ring"]`, so without iroh's port mapper and metrics). An independent security review of the first version found no way to pair without the current code or to reach `vesta/api/1` without a paired key; what it did find is fixed as listed here, or listed as still open.

### Implemented and tested
| Rule | Where | Test |
|---|---|---|
| QR payload and link, strict decoding, secret from the OS CSPRNG, constant-time compare, `Debug` redacted | `payload.rs` | unit tests (round trip, every truncation, unknown version, garbage, foreign links) |
| Window: role fixed at open, guests need a future end time, rotation every 30 s, current and previous secret accepted, single use, closes by itself after 10 min, replaced window | `window.rs` (pure state machine, time and randomness passed in) | unit tests |
| Rotation and the 10-minute limit run on a monotonic clock **and** the wall clock, whichever gets there first: setting the wall clock back cannot keep a code or the window alive, and a jump ahead only closes early | `window.rs` (`Moment`), `Clock::monotonic` | unit tests; loopback test |
| No failure counter and no shared limit on pairing: junk from other keys never keeps a real phone out | `host.rs` (hook) | loopback test (40 wrong codes with the clock standing still, then junk in parallel with the real phone) |
| Before the handshake: QUIC Retry (the sender must prove its address), at most 8 handshakes in progress per source (an IPv4 address or an IPv6 /64) out of 64, handshake dropped after 5 s | `host.rs` (`accept_loop`, `handshake`) | unit tests for the per-source count; Retry runs in every loopback test; **no test with stalled handshakes** |
| A silent peer, an unfinished, an oversized or a truncated pairing request: dropped, nothing changes | `host.rs` (`serve_pair`) | loopback tests |
| Hub identity (`identity.key`, `0600`, created on first start) and `clients.json`; the directory is fsynced after each rename; temporary files left by a crash are swept at start; one hub per data directory (an OS file lock on `clients.lock`, so two hubs cannot overwrite each other's list or undo each other's removals) | `store.rs`, `lib.rs` | unit tests (mode, restart, damaged file, newer schema, failed save, sweep, lock); loopback test (second hub refused) |
| A restart keeps the home where its phones left it: without `LinkOptions::bind`, the link listens on every interface on the port it used last time (`link.json`), IPv4 and IPv6, and remembers the port it ends up on. If that port is taken it listens on another, says so in the log, and remembers the new one; a damaged `link.json` is replaced, one from a newer version is left alone. `LinkOptions::bind`, when set, wins and nothing is remembered | `host.rs` (`bind_where_last_time`), `store.rs` | unit tests; loopback tests in `tests/proxy.rs` (the home stopped and started again on the same data directory: the phone's proxy reconnects by itself, still paired, same session; the old port taken: another port, remembered) |
| Guest expiry cannot be undone by the clock: an expired guest is **deleted** from `clients.json`; the latest time seen is stored (`latest_time`) and time never counts as earlier than it or than any stored added/last-seen time | `store.rs` (`purge`, `observe`), `host.rs` (tick) | unit tests; loopback test (clock set back, then restart) |
| No trustworthy time: while the clock reads more than 5 s earlier than the latest time seen, guests are not listed, not accepted and disconnected (not deleted); everyone else is unaffected | `store.rs` | unit test; loopback test |
| Removing a phone never fails open: it is cut off, refused by the hook and gone from memory **before** the save; if the save fails the caller gets an error and the save is repeated until it works | `host.rs` (`remove_phone`, deny set), `store.rs` (`remove`, `flush`) | unit test; loopback test (data directory gone) |
| Endpoint: `Minimal` preset, `RelayMode::Disabled`, no address lookup service: iroh publishes and resolves nothing. (The home's own multicast DNS name, below, stays on the home network: link-local multicast, which routers do not forward.) | `host.rs`, `client.rs` | by construction |
| `vesta/pair/1` only while a window is open, otherwise closed right after the handshake (`after_handshake` hook) | `host.rs` | loopback test (never opened, closed, timed out) |
| Pairing only at home-network addresses: the hook requires every path's remote address to be private, unique-local, link-local or loopback; the QR code only carries such addresses; the phone only dials and stores such addresses | `payload.rs` (`is_home_network`), `host.rs`, `client.rs` | unit test of the address rule; loopback test of the hints and of the phone's refusal. **The hook's refusal of a public source address is not exercised** (it needs a non-private peer) |
| `PairRequest`/`PairResponse`; the phone only talks to the key in the QR; a fresh key per home | `wire.rs`, `client.rs` | loopback tests |
| A used secret answers loudly on both sides (`LinkEvent::CodeReused` with the phone that used it; the second phone gets "someone else used this code") | `window.rs`, `host.rs` | unit test; loopback test |
| A phone of this home that scans a code for a lesser role is refused and the code stays unused; a changed role or end time closes its open connections | `host.rs` (`Shared::pair`) | loopback test |
| `vesta/api/1` admits only paired, unexpired keys (hook); at most 4 connections per phone and 16 streams at once on each (`max_concurrent_bidi_streams`; no one-way streams); each stream is handed to the Hub as bytes with the phone's opaque id (`PhoneStream`, through `PhoneLink::take_streams`) | `host.rs` (`LinkHost::api_streams`) | loopback test |
| **Hub:** each stream is served by hyper (`http1` with upgrades) with the same Axum routes as the loopback listener, without its loopback parts: no session cookie, no Host/Origin guard, no login route, no UI. Every request gets an `Identity` for the phone that opened the stream (set by the Hub, never read from a header) with its role looked up through the link **for that request**; a phone that is gone gets `401 not_paired` | `vesta-hub`: `tunnel.rs`, `auth.rs` (`IdentityKind::Phone`) | `tests/phone_api.rs` (in-memory streams, `MemoryLink`); `tests/phone_link.rs` (end to end: a real `LinkHost`, the Hub, and `vesta_link::client` pairing, then `GET /api/v1/devices` and a WebSocket command over `HomeConnection::open_stream`) |
| Authorization in one place, from `Identity` and the current role: admins everything; members everything except settings; guests everything except settings, sensitive commands and activating scenes. A route that is not in the table is a setting (admins only) | `vesta-hub`: `access.rs` (route table, `CommandRights`), `runtime.rs` (`execute` checks the rights before `confirmed`) | unit tests; every role against every class of route and command in `tests/phone_api.rs` |
| WebSocket commands are checked against the role **at the time of each command**; `phones_changed` and `pairing_alert` go to whoever is an admin when the message is sent. A changed role counts from the next request and the next message on open connections, even when the link leaves them open | `vesta-hub`: `ws.rs` | `tests/phone_api.rs` (a member made a guest, an admin and a member again on one socket and one kept-alive stream) |
| Removal and the end of a guest's time cut off what the phone has open **on the Hub's side too**: every stream of that phone, upgraded WebSockets included, fails at once on the link's next event, and at the latest within a second (the Hub checks open streams against the list of phones every second); its socket is closed with `1008` | `vesta-hub`: `tunnel.rs` (`Open`, `Cut`), `ws.rs` | `tests/phone_api.rs` (removal on an in-memory link that closes nothing itself; a guest whose time ends); end to end in `tests/phone_link.rs` |
| What a phone can make the Hub hold: 16 streams served per phone and 128 in all (beyond that `503 busy` and the stream is closed; a WebSocket keeps its place while open); 30 s to send a request's headers, which also closes a kept-alive connection left idle; 16 KiB of headers; 64 KiB of body unless a route allows less (or, for the dashboard, 256 KiB); 120 s per request | `vesta-hub`: `tunnel.rs` | `tests/phone_api.rs` (busy, header and body limits, idle streams) |
| Last-seen times stay in memory and reach the file at most once a minute, not on every connect and disconnect | `store.rs` (`touch`, `flush`) | unit test |

Loopback tests (`crates/vesta-link/tests/pairing.rs`) run a home and phones as iroh endpoints in one process, without relays or internet. `cargo run -p vesta-link --all-features --example pair_in_process` shows the whole flow.

### The phone's side
Feature `client` of `crates/vesta-link`. Only this feature compiles the proxy and uses hyper directly (its HTTP/1 server and client; iroh already depends on hyper's client), so hub-only builds do not carry it.

| Rule | Where | Test |
|---|---|---|
| The homes of this phone (`homes.json`: `schema_version`, per home the hub's EndpointId, the opaque home id, the home's name and a name given on the phone, role, a guest's end time, cached addresses, when it was added; which home is active, one at a time). Atomic writes, files `0600`, folders the phone creates `0700`; a damaged file or one from a newer version is refused, never replaced; every change takes an OS lock and reads the file again first, so two programs on one folder keep each other's changes | `homes.rs` | unit tests (restart, rename, mode, damaged, newer schema, temp-file sweep, two writers) |
| "Remove this home" deletes the key first, then the entry; adding saves the key first and takes it back if the entry cannot be saved; a lost key is reported as "Add this phone again" | `homes.rs` | unit tests; loopback test |
| The home's name from `PairResponse` is cleaned with the rule for names that come from elsewhere (`vesta_core::clean_name`: no control, invisible or text-reordering characters, at most 40 characters) before it is stored or shown; a name typed for a home on the phone follows the rule for typed names (kept as typed, or refused) | `client.rs`, `homes.rs` | unit tests |
| Cached addresses: where the home answered (home-network addresses only, newest first, the path in use first, at most 8), remembered after every successful connection next to the QR code's hints, and saved **before** the app is told it is connected, so the next attempt never starts from an older list and two connections in a row cannot save out of order; every attempt to reach the home uses the latest of them | `homes.rs`, `proxy/upstream.rs`, `client.rs` (`remote_addrs`) | unit test; `tests/lookup.rs` (the first address the phone would try is one where the home answers now, whatever its family or port; the home moving IPv4 → IPv6, IPv6 → IPv4, or to another port) |
| The local proxy listens on `127.0.0.1` only and serves the bundled UI itself, from a source the app supplies (`UiSource`; a directory read into memory for development), with the hub's UI headers (CSP, `nosniff`, `no-referrer`) | `proxy/mod.rs`, `proxy/ui.rs` | loopback test |
| Only `/api/*` is forwarded, each TCP connection from the WebView over its own QUIC stream (kept for its next requests), WebSocket upgrades included; paths that climb out of `/api` (`..`, `.`, empty segments, also percent-encoded) are refused; the sign-in route is answered by the proxy and never forwarded | `proxy/mod.rs` | loopback tests (keep-alive, WebSocket echo, the home never sees the UI or the sign-in) |
| Every request, upgrades included: exact `Host` and (when present) `Origin` of the proxy's own origin, port included (`403`); every `/api/*` request: the session cookie (`401`), and not started by another site by the browser's account (`Sec-Fetch-Site` `same-site` or `cross-site`: `403`; a page on another local port navigating here sends the cookie and no `Origin`); refusals close the connection; the cookie never leaves the phone | `proxy/mod.rs`, `proxy/session.rs` | loopback tests (no cookie, forged cookie, other ports, `null`, a rebinding host, no `Host`, another site's navigation, refused upgrades) |
| One-time login code (128 bits, single use, 60 s) redeemed into a 256-bit session in an `HttpOnly; SameSite=Strict` cookie, constant-time compares, as in `local-session.md` | `proxy/session.rs` | unit tests; loopback test |
| No HTML or JavaScript from a home reaches the WebView: a home's answers keep only a short list of headers (no `Set-Cookie`, `Location`, CORS or policy headers), anything but JSON, text, a raster image or bytes is sent as `application/octet-stream`, every answer carries `Content-Security-Policy: default-src 'none'; frame-ancestors 'none'; sandbox`, and a `101` the WebView did not ask for is refused | `proxy/mod.rs` | unit tests; loopback test with a hostile home |
| Switching homes re-targets the proxy, ends every session and code and closes every open connection, the WebSocket included | `proxy/mod.rs` | loopback test (two homes) |
| The home's name as it is now: after every connection the proxy asks the home once (`GET /api/v1/home`, on one stream of its own besides the 12, at most 4 KiB, 10 s) and keeps the name in `homes.json`, cleaned like the one from `PairResponse`; a name given on the phone still wins on screen. On the home's side, the Hub tells the link its name when it starts and whenever it changes (`PhoneLink::set_home_name`), so a phone that joins after the first run named the home is told that name | `proxy/home_name.rs`, `homes.rs`; `host.rs` (`LinkHost::set_home_name`); `vesta-hub`: `runtime.rs` | `crates/vesta-hub/tests/phone_proxy.rs` (a new home named after the link started, a rename while a phone is paired); `tests/pairing.rs`; unit test |
| Plain, typed outcomes for the app (`LinkState`): connecting, connected, the home does not answer right now (tried again with backoff, 1 s doubling to 30 s, sooner when a request is waiting), removed, a guest's time is over, the key is lost | `proxy/upstream.rs` | loopback tests (home stopped and started again, removal, guest end) |
| Bounds, sized to the hub's: concurrent connections (32), streams open to the home (12, well under the 16 a hub allows a phone's connection; a request waits briefly for one, then `503`), request head size (16 KiB) and header count, request and response body sizes, the time to send a request head (10 s, which also closes an idle kept-alive connection and frees its stream), to wait for the home, and for its answer (130 s, longer than the hub's 120 s per request) | `proxy/mod.rs` (`Limits`) | loopback tests |

`crates/vesta-link/tests/proxy.rs` runs homes as iroh endpoints with a small test double that answers HTTP on the streams it gets (in place of the hub's router), a phone joined to them, and HTTP and WebSocket clients in the WebView's place. The `home_double` and `phone` examples run the same pieces as two programs: see the crate documentation. `crates/vesta-hub/tests/phone_proxy.rs` runs the proxy against the Hub's own router over the real link: sign-in, the devices, the Hub's role check, a command over the WebSocket, and removal.

### Finding the home again on the home network
Always compiled: the lookup secret, the name derived from it, the seam (`Announcer`, `Finder`) and an in-memory network for tests. Feature `mdns`: real multicast DNS (RFC 6762, 6763) through `mdns-sd` 0.22 (pure Rust, maintained, both halves, one thread per daemon, no records of its own), for desktops and Android. `vesta-hubd` announces its home whichever way it is run with a link (`--home DIR`, or `--data-dir`; a test in `apps/hubd` covers both); the `phone` example looks it up when built with `mdns`.

| Rule | Where | Test |
|---|---|---|
| A per-home **lookup secret**: 32 bytes from the OS CSPRNG in `lookup.key` (`0600`, made private again if it is not), apart from the identity. Never logged (`Debug` is redacted), compared in constant time, wiped on drop. A file of the wrong size is replaced and the log says what that costs; any other read error stops the link, as for `identity.key` | `lookup/mod.rs`, `store.rs` | unit tests |
| Every phone added gets it in `PairResponse` (`lookup`, base64url) and keeps it in its entry in `homes.json` (schema 2). Homes from version 1 files have none and are never looked up | `wire.rs`, `client.rs`, `homes.rs` | unit tests; loopback tests |
| Versions: a phone of this version refuses an answer without the secret with `PairError::Protocol` ("the home answered something this version does not understand") rather than join a home it could never find again; an older phone ignores the field and pairs as before; an older app refuses a version 2 `homes.json` instead of writing it back without the secrets | `wire.rs`, `client.rs`, `homes.rs` | unit test; loopback test (an older home) |
| The name, from `mac(label) = HMAC-SHA256(key = secret, "vesta lookup v1 " ‖ label)`: the first 16 bytes as a big-endian integer, written as 15 lowercase letters (repeated division by 26, least significant first), for three labels: service type `_<letters>._udp.local.` (`service`), instance (`instance`) and host name `<letters>.local.` (`host`). About 70 bits each; 15 is the most DNS-SD allows for a service name, and letters alone always make a valid one | `lookup/mod.rs` | unit tests (fixed vectors computed separately with Python's `hmac`) |
| The home's name plays no part: renaming the home (the first run names it after the link started; `PhoneLink::set_home_name`) changes nothing that is announced, and every phone gets the same secret whenever it joins | `host.rs` | `tests/lookup.rs`; `apps/hubd` (`--home`, named after start) |
| While the link runs with an `Announcer`, the home is announced under that name: SRV on the link's port, A and AAAA records for its home-network addresses on that port (the QR code's hints; each interface only sends its own), an empty TXT record, and the derived host name, never the device's. Nothing names VESTA, the home or its key | `host.rs` (`announce`), `lookup/mdns.rs` | `tests/lookup.rs`; `tests/mdns.rs`; by hand with `dns-sd` (a scan of service types shows `_<15 letters>._udp`, resolving it gives a random host and the port) |
| A new address is announced without a restart: iroh's network monitor reports the device's addresses, and the announcement is registered again (other devices are told to forget the old records). Nothing is announced while the home has no address | `host.rs` (`follow_addrs`, `keep_announced`) | unit test (addresses fed through a channel). **Not exercised with a real interface change** |
| Shutdown says goodbye (the records again with TTL 0) and stops the daemon; a link dropped without shutdown stops announcing too | `host.rs`, `lookup/mdns.rs` | `tests/lookup.rs`; `tests/mdns.rs`; by hand (`dns-sd -B` shows `Rmv` when `vesta-hubd` stops) |
| Announcing is a convenience: without multicast the link runs anyway, and the log says phones cannot find the home if its address changes | `host.rs` | by construction |
| The phone looks the home up **only when nobody answers at its cached addresses**, the home gave it a secret and the app supplied a `Finder`: the first lookup at once, then from 5 s doubling to 60 s, sooner (never closer than 5 s) while a request waits for the home; each lookup takes at most 3 s. A lookup that reaches the home resets the backoff | `proxy/upstream.rs` (`Lookups`), `proxy/mod.rs` (`ProxyOptions::finder`, `lookup_timeout`, `lookup_retry`) | unit test of the backoff; `tests/lookup.rs` (no lookup while the cache works; one when it is wrong; none without a secret) |
| What a lookup returns is a hint: home-network addresses only, no link-local IPv6, at most 16. Each one is tried **in its own attempt**, all at once; iroh checks the home's key on every attempt, so a false answer can make an attempt fail but never succeed against another endpoint, and nothing is cached from it (only where a connection to the home's key answered) | `lookup/mod.rs` (`usable`), `proxy/upstream.rs` (`connect_found`) | `tests/lookup.rs` (a forged answer pointing at another iroh endpoint: no handshake with it completes, the phone is never "connected" or "removed", the address is not cached; with the home back elsewhere, the home is reached) |
| The typed outcomes stay truthful: only the home can say "removed" (its close code needs a completed handshake with its key); a wrong secret or nothing found stays "does not answer right now" | `proxy/upstream.rs` | `tests/lookup.rs` (a removed phone that finds its home by name hears "removed"; a wrong secret) |

`tests/lookup.rs` runs homes and a phone in one process over the in-memory network, on loopback (the cached address wrong; the home back on another address and port while the phone runs; a wrong secret; a forged answer; shutdown). `tests/mdns.rs` runs the same with real multicast DNS on this machine's networks, on its own port (not 5353): each test first checks that a lookup of its home comes back and otherwise passes with "skipped: multicast DNS does not work on this machine (why)" on standard error; `VESTA_REQUIRE_MULTICAST=1` makes that a failure.

**Why the name never changes.** A name that changed every day would hide little and break much. On the home network the same device is already recognisable without it: by its MAC address, by the port it keeps (`link.json`), and by the key it answers any connection with. And both sides would have to agree on the date: after a power cut a hub without a battery-backed clock (a Raspberry Pi) starts at the wrong time until it reaches the internet, which is exactly when its phones need to find it. So the name is fixed for the life of the home; the cost is spelled out in the threat model (a phone asking for it on other networks).

**Platforms.**
- **Desktop** (Linux, macOS, Windows): feature `mdns`. macOS 15 and later ask for Local Network permission the first time an app reaches the home network; a program run from a terminal uses the terminal's permission.
- **Android:** feature `mdns`, and the app must hold a `WifiManager.MulticastLock` (permission `CHANGE_WIFI_MULTICAST_STATE`), or many Wi-Fi chips drop incoming multicast: on the tablet for as long as the link runs (the foreground service that hosts the hub), on a phone at least while it looks its home up (simplest: while the app is in the foreground). The phone's app holds one while it is on screen and looks its home up (`ProxyOptions::finder`); the tablet's side (`LinkOptions::announcer`, the lock for the service) is not done here.
- **iOS: not built.** iOS needs Apple's multicast entitlement (`com.apple.developer.networking.multicast`, granted on request) and Bonjour through the system; the plan is a Swift plugin with `NWBrowser` that implements `Finder` (it gets the type from `LookupName::bonjour_type`) and hands the proxy the addresses it resolves. **To be checked before building it:** a browsed type must normally be listed in `NSBonjourServices`, and a per-home type cannot be listed ahead of time. Whether the multicast entitlement lifts that, or the app must run `mdns-sd` itself over sockets with the entitlement, is open. iOS 14 and later ask for Local Network permission the first time the app reaches the home network, which is already when it adds itself (pairing dials the QR code's home-network addresses), so the app explains why before the first scan, and shows how to turn it back on if the person said no: without it the phone cannot reach the home at home at all, not only find it.

### The phone's app
`apps/tauri` built **without** `hub` (`apps/tauri/src-tauri/src/phone/`, the plugin `apps/tauri/plugins/phone` for Android, the screens in `web/src/phone/`). The frontend stays one codebase: the phone's screens are a part of the same UI that only the phone's shell turns on (the page asks the shell with `phone_state`; the wall panel's shell has no such command, a browser no shell). Shell pages of their own would have needed a second origin (`tauri://localhost`) with its own IPC grant and navigation rule, and a second copy of the look.

| Rule | Where | Checked |
|---|---|---|
| The shell starts the proxy on `127.0.0.1` (the port of the last run when it is free, `phone-port` in the app's data folder), serving the UI embedded in the app; mDNS lookups on desktops and Android (`lookup::Mdns`), a Wi-Fi multicast lock on Android while the app is on screen | `phone/mod.rs`, `phone/ui.rs`, `PhonePlugin.kt` | macOS debug build; Android emulator. The lookup after an address change is **not exercised** in the app |
| The window signs in with the proxy's one-time URL, and with a fresh one whenever the proxy switches homes (which ends every session); on Android, a WebView rebuilt for a configuration change is signed in again. The code never reaches the page | `phone/mod.rs` (`PhoneShell`), `phone/android.rs` | macOS (join, show, switch, remove); Android (show, restart). The rebuilt-WebView case is **not exercised** on the phone |
| IPC only for the exact proxy origin, only the phone commands (and on mobile five of the scanner's: check, ask, open settings, scan, cancel; never `vibrate`, the kiosk commands or Tauri's own); navigation to any other origin refused | `panel.rs` (`grant_for`, `may_navigate`), `phone/mod.rs` (`permissions`) | unit tests (`the_grant_names_one_exact_origin`, `the_window_stays_on_its_origin`, `the_page_gets_the_phone_commands_and_nothing_else`) |
| No home yet: "Scan the code on your wall panel", one sentence on where the code is, the camera explained before Android's question, "The camera is off for VESTA" and the phone's settings after a "no" for good | `web/src/phone/ScanScreen.tsx`, `phone-store.ts` | `phone-store.test.ts`; Android emulator (ask, refuse once, refuse for good, settings, allowed) |
| The link reaches Rust from the scanner (the page hands it to `phone_join` at once and keeps nothing), from Android when the phone's camera app opens `https://pair.usevesta.com/p#…` (Kotlin to Rust, never through the page), or in a debug build on a computer from its terminal. Never logged | `platform/phone.ts`, `PairingLinks.kt`, `phone/android.rs`, `phone/dev.rs` | Android emulator (an intent with the link); macOS (terminal) |
| Typed join outcomes, in plain words: "<home> is ready" (then "Show <home>", or "Not now" when another home is on screen), "Someone else used this code", "The code is no longer on screen", "This is not a VESTA code", "You need to be at home, on the same Wi-Fi", busy, needs an update, failed | `phone/state.rs` (`outcome_of`), `ResultScreens.tsx` | unit test of the mapping; `phone/tests.rs` against a real `LinkHost` on loopback (not a code, joined, the same code again, a closed window, a home not on this network) |
| Several homes, one on screen: its name in the header; the list with each role ("Guest until Sunday, 7:30"), "Add another home", "Remove this home" (its key, then its entry, on this phone only; the next home is shown). Handles for the page are a keyed hash of the home's key, new each run, refused when ambiguous | `HomeMenu.tsx`, `phone/state.rs` (`Handles`), `phone/mod.rs` | `phone/tests.rs` (switch, remove the one on screen, remove the last); macOS (two homes, switch, remove: the keychain item went) |
| The link's outcomes: "This phone was removed from <home>", "Your time as a guest of <home> is over", "Add this phone to <home> again" (a lost key), each with its ways on; not answering is said only after 20 s, counted from whichever notices first, the link or the page's live connection | `ResultScreens.tsx` (`GoneScreen`), `PhoneApp.tsx`, `logic.ts` | `phone/tests.rs` (removed); `logic.test.ts`, `phone-store.test.ts`; macOS (removed, add again, the home stopped); Android (removed). A guest's time running out is **not exercised** in the app |
| A member's or a guest's phone does not offer arranging the screens or the home's settings (only "This screen"); the home refuses them anyway. A phone is not a wall panel: no screensaver, no doorbell overlay, the screen is not kept on (the panel plugin's keep-screen-on is turned off), the first run is the wall panel's ("<home> is still being set up") | `app/viewer.ts`, `DashboardScreen.tsx`, `DisplaySettings.tsx`, `LiveApp.tsx`, `PanelPlugin.kt` (`useOnPhone`) | `logic.test.ts`; macOS (member: no Edit, Settings shows "This screen" only; guest: the door refused); Android (no keep-screen-on flag on the window) |

**Keys, platform by platform.** One key per home, made in Rust, never sent anywhere.

| Platform | Key at rest | Homes (`homes.json`) | Real? |
|---|---|---|---|
| Android | A file per home sealed with AES-256-GCM by a key in the Android Keystore (`KeySeal.kt`: not exportable, in secure hardware where the phone has it; `SealedFileKeyStore` in `vesta-link`) | `noBackupFilesDir/phone/` with the sealed keys: Android leaves it out of its backups, and the Keystore key cannot be backed up at all | Yes. Checked on the emulator: a 61-byte sealed file, opened again after a restart |
| macOS | The login keychain, a generic password per home (`com.usevesta.app.home-key`) | The app's data folder | Yes, the legacy file keychain (the data-protection keychain needs a signed app with an entitlement). A rebuilt debug app is asked for the login password once per build; `VESTA_DEV_FILE_KEYS=1` makes a debug build use files instead. Checked: `cargo test -p vesta-app -- --ignored keychain`, and the app end to end |
| Windows, Linux | **`0600` files** (`FileKeyStore`): DPAPI and Secret Service are not wired | The app's data folder | The documented fallback, said in the log; no keystore |
| iOS | Not built: the Keychain, `kSecAttrAccessibleWhenUnlockedThisDeviceOnly` (the app only connects while it is open) | | No |

**Opening the app from the phone's own camera.** The code is an `https://` link, so the camera app offers to open it. Android: an activity alias with a `VIEW`/`BROWSABLE` filter for `https://pair.usevesta.com/p`, `autoVerify="true"`, enabled from installation. Until the domain serves `/.well-known/assetlinks.json` naming `com.usevesta.app` and the SHA-256 fingerprint of the release signing certificate, Android 12 and later open such links in the browser (the person can still allow VESTA in the app's "Open by default" settings); the app's own scanner works either way. A hub with another pairing domain is not covered by the filter. iOS: `/.well-known/apple-app-site-association` with the Team ID and bundle id, and the Associated Domains entitlement. Neither file exists yet: the domain is not the project's yet.

**The app's scanner** is Tauri's own (`tauri-plugin-barcode-scanner` 2.5, Apache-2.0 OR MIT), in "windowed" mode: the camera shows behind the page, which turns see-through and keeps a frame, a hint and "Cancel". On Android it reads codes with Google's ML Kit through **Google Play services**, which downloads the model the first time a code is read: no in-app scanning without Play services or before that download (the camera app's link still works). On iOS it uses AVFoundation. It needs `CAMERA` (and declares `VIBRATE` and a required `android.hardware.camera.any`, which would hide the app on the Play Store from devices without a camera).

**Checked on the Android emulator** (`vesta_tablet`, Android 15, arm64, `-read-only -no-window`, only `com.usevesta.app`, shut down afterwards): the phone build installed in place of the tablet's for that session; the scan screen; the camera question, a "no", a second "no" ("The camera is off for VESTA"), the app's settings, allowed; the viewfinder over the camera. The emulator's camera cannot see a wall panel, and its preview stayed black; ML Kit answered "Waiting for the barcode module to be downloaded" and Play services started to fetch it, so the scan was cancelled there (the session was read-only: nothing it fetched was kept). Then a member's link from `vesta-hubd --home` on this computer, sent as the camera app would (`am start -a VIEW -d 'https://pair.usevesta.com/p#…'`): the emulator reached the home's link over UDP (its NAT to the computer's home-network address), "Demo Home is ready", "Show Demo Home", the home's panel (a light switched on by the member reached the home), a restart (the key opened by the Keystore), and "This phone was removed from Demo Home" after the panel removed it.

**iOS: what the build will need** (not generated here: no Apple developer account): `pnpm tauri ios init` and a build without `hub` (a `compile_error!` stops one with it); a development team; `NSCameraUsageDescription` (the barcode scanner refuses to start without it) and `NSLocalNetworkUsageDescription`, in English and Spanish through `es.lproj`, the way the macOS app's Local Network sentence is bundled; the multicast entitlement (`com.apple.developer.networking.multicast`, granted by Apple on request), and the open question about `NSBonjourServices` ([Finding the home again](#finding-the-home-again-on-the-home-network)); a Swift plugin with `NWBrowser` that implements `lookup::Finder` and hands the proxy the addresses it resolves; the Keychain key store above; Associated Domains with `applinks:pair.usevesta.com`; and the plain-words Local Network explanation before the first scan (iOS asks when the app first reaches the home network, which joining does).

**Not done, or different from the design:**
- The link passes through the page when the app's scanner reads it (the plugin answers the page); the page hands it over at once, but a JavaScript string cannot be wiped. The same holds for the key bytes crossing to Kotlin for sealing (JVM strings).
- Granting the scanner's commands to the page goes beyond "only the app's own commands"; a scanner Rust can call directly (the plugin has no Rust API) would avoid it.
- Both Android builds carry each other's declarations, since Android libraries cannot follow Cargo features: the phone's APK has the tablet's foreground service, notification and battery permissions (unused), and the tablet's APK the scanner (`CAMERA`) and the link filter (there a link only opens the panel). Two app packages, or a build flag Gradle can read, would separate them.
- The phone's role is the one it joined with (the home has no way to change it yet); hiding settings by role is cosmetic, the home decides.
- Invite links for devices without a camera are v1.1; a computer can only join from its terminal, in a debug build.
- The kiosk commands are registered in the phone's build but not granted: an iPad used as a wall panel (with a headless hub) will want them, behind a choice not designed yet.

### Differences from the design above
- **The hub key is not secret on the home network.** iroh's server answers every handshake with the hub's key, whatever the client asks for, so any device that can reach the hub's port learns its EndpointId with one connection attempt. ("Semi-secret" in the Identities table holds only against people who are not on the home network. A phone does **not** give it away to someone merely listening: iroh 1.5 does not put the hub id in the ClientHello.) What an id is good for without a paired key is the "Anyone who learned the hub's EndpointId" row of the threat model.
- **No global rate limit on unknown keys.** The design asked for one in the hook. There it bounds nothing (the handshake is already paid for and the answer is a refusal either way), and on the pairing path it let anyone on the Wi-Fi keep real phones out, against the threat model. What strangers can cost is bounded before the handshake instead (Retry, per-source cap, timeout; see the table).
- **0-RTT.** iroh's server TLS configuration always allows early data (`max_early_data_size = u32::MAX`) and the endpoint builder has no switch for it, so early data cannot be refused at the TLS layer. The guarantee rests on what this document asked for: the hub obtains a connection only by awaiting the complete handshake and never calls `into_0rtt`, so nothing a phone sends is read before that phone has proved it is live; a replayed first flight never completes a handshake and never reaches a handler. Streams flagged as early data are refused as well. Two limits, stated plainly: a client that chose to put its request in 0-RTT packets would still have it processed, but only once its handshake has completed (VESTA's own client never sends early data: it makes a new endpoint, hence no session ticket, for every connection); and the test is a **source check** (it searches every source file of the crate for the `into_0rtt` call), not a network test with a replayed flight.
- **"Direct path only" became "home-network addresses only"** for pairing. A direct path can also come from the internet (a port forward, IPv6 without a firewall), so a direct path alone did not make a photographed code useless away from home. The hub still listens on every interface, and `vesta/api/1` is not limited to home-network addresses. A home that only has public IPv6 addresses on its network cannot pair over them; it needs IPv4 or unique-local IPv6. Not exercised against a relay either (relays are off).
- **Used secrets** are remembered until the window closes or is replaced (longer than "until it expires"). After that a reused code is simply refused, without an alert. If the panel closes the window as soon as a phone joins, a later reuse of that code is not reported as "someone else used this code" (the addition itself was announced).
- **The window stays open** after a phone joins, and the code on screen is replaced at once, so the next phone scans a fresh one.
- **Window times.** `rotates_at` and `closes_at` given to the panel are wall-clock times worked out when they are read; decisions use the two clocks described in the table. The monotonic clock does not run while the device is suspended; the wall clock covers that.
- **The time floor fails closed, sometimes too closed.** If the hub's clock once ran far ahead (a wrong time source) and that time was saved, guests stay refused, and new guests cannot be used, until real time catches up with the saved `latest_time` (or someone deletes that field from `clients.json`). Members and admins never depend on the clock.
- **`PairResponse`** also carries the guest's end time and the lookup secret. `clients.json` also holds the opaque `home_id` and `latest_time`.
- **Names.** The suggested name is trimmed, stripped of control, invisible and text-reordering characters (this also removes zero-width joiners inside some emoji) and cut to 40 characters; an empty suggestion is stored as "Phone" until the household names it.
- **A refusal reaches the phone as a close code**, not as a message, when the hook closes the connection (no window open, not paired, not on the home network). After connecting on `vesta/api/1` the client waits 300 ms for such a close before calling the connection usable; a slower refusal shows up on the first stream instead.
- **Announcing is not tied to the pairing window.** The "Starts announcing itself on the home network" step is not built as drawn: the home is announced under its lookup name whenever the link runs (with an announcer), window or not, and pairing still goes through the QR code's address hints.
- **Not iroh's own local discovery.** iroh's multicast DNS address lookup announces the endpoint id in the clear, which "a LAN scan shows some device" rules out; the home announces its derived name with `mdns-sd` instead, and iroh itself still resolves nothing.
- **Every address a lookup finds is tried on its own.** One iroh attempt over several addresses keeps the first server that answers; a false answer at one of them would then fail the attempt the home's own address would have won. The cached addresses and the QR code's hints are still tried together, as before.
- **The phone asks for its home's name away from home too**, whenever the home does not answer (in v1 that is always the case away from home), within the lookup backoff. Someone on that network can recognise the same phone by it (see the threat model). Holding lookups back on networks that are clearly not home is a planned hardening.
- **A removed phone keeps the lookup secret**: the secret is not rotated (see Planned hardening).
- **Logs.** `vesta-link` never logs keys, links or secrets. iroh's own tracing spans carry a short prefix of the endpoint id, which a log formatter that prints span fields will show.
- **Guests: no per-guest choice yet.** The Roles table says a guest may use "only what the admin allowed". Choosing that per guest is a later feature; until then the Hub applies the conservative rule: a guest sees the whole home and may send every everyday command (lights, blinds, fans, the charger's hours), but **no sensitive command** (unlock, open a door, gate or garage, fire a door strike, unlock a charger), confirmed or not, and no settings. Members may send sensitive commands with `"confirmed": true`.
- **Settings is an allow-list.** "No settings" is enforced as: members and guests may only `GET` the devices, the dashboard, the scenes, the home's name and the WebSocket (and `/api/v1/health`), and members may also activate a scene (`POST /api/v1/scenes/{id}/activate`); every other route, including any route added later, is for admins until it is put in the table in `access.rs`. The phone, sign-in, things and scene routes keep their own role check as well.
- **What was already running keeps running.** A WebSocket command a phone sent before it was removed or demoted runs to completion (it was allowed when it arrived); an HTTP request still being handled when the phone's stream is cut does not get to answer.
- **A guest's end and a removal look the same to the phone**: the home closes both with the same code (and an expired guest is deleted, so a later attempt is just "not paired"). The phone tells them apart by its own clock: a guest whose end time has passed is "time is over", anyone else is "removed". A guest phone whose clock runs late shows "removed" instead.
- **The UI is served without a session**, like the hub's: it is the app's own public bundle. `Host` and `Origin` are checked on it too; the cookie is needed for every `/api/*` request.
- **When the home cannot be used**, `/api/*` answers are bodiless statuses made by the proxy: `503` (no home active, or it does not answer right now, with `Retry-After`), `410` (removed, a guest's time is over, the key is lost), `502`/`504` (the home's answer was broken or late), `413` (request body too large). The app learns why from the typed status, not from these.
- **The proxy's session code is a copy** of the small part of `vesta-hub`'s `auth.rs` it needs (phones build without the hub); the UI-serving rules are a copy of `assets.rs`. Both should become shared code.

### The settings PIN (`vesta-hub`)
| Rule | Where | Test |
|---|---|---|
| 4 to 8 digits; Argon2id (RustCrypto `argon2`, OWASP baseline parameters), random salt, constant-time compare, one check at a time; never logged, echoed or in an error. Anything that is not 4 to 8 digits (stray spaces included) is `422 pin_invalid` and **not counted** | `pin.rs` | unit tests; `tests/phones.rs` (parallel guesses, no PIN in any answer or log line) |
| Fails closed: no record while the home has phones of people who live here, or a record this hub cannot use (damaged, newer schema), counts as **set but unknown**: every check is `403 pin_unknown`, no new PIN can be chosen from the panel, the file is never overwritten, `GET /api/v1/pairing` says `pin_unknown: true`. Only a home without such phones, or a record cleared on purpose (`PinRecord::cleared`, written by `vesta-hubd clear-settings-pin`), lets the panel choose one | `pin.rs` (`PinState`), `phones.rs` | `tests/phones.rs` (phones and no file; damaged, newer and empty files; cleared record) |
| A damaged or newer PIN file does not stop the hub: the home runs, guests can be added, only what needs the PIN waits | `lib.rs` (`with_pin_store`), `pin.rs` | `tests/phones.rs` (a hub starting with a damaged or newer file) |
| The count of wrong PINs and the end of the lock are saved with the hash, and a guess is saved as wrong **before** it is checked: a guess that cannot be saved is not checked. Restarts and power cuts give no fresh guesses, and the lock keeps doubling across them. A lock carried across a restart follows the wall clock and is never longer than the count earned | `pin.rs` | unit tests; `tests/phones.rs` (paused time and a real file, three restarts) |
| A check or a change runs to its end as its own task, and memory is updated in the same step as the save: a request dropped half way cannot leave memory and file disagreeing, nor a change unannounced | `pin.rs` (`one_step`, `save_now`) | unit test (a change whose request is aborted mid-save) |
| Every admin session hears `pairing_alert` `pin_chosen` / `pin_changed`, with or without a link; a phone's role is checked for each alert | `pin.rs`, `ws.rs` | `tests/phones.rs`; `tests/phone_api.rs` (admin, member, guest and a member promoted while connected) |
| Renaming or removing a phone that is not a guest's takes the PIN, in the JSON body (`PhoneUpdate.pin`, `RemovePhone.pin` on `DELETE`), never in the URL | `phones.rs` | `tests/phones.rs`; `tests/phone_api.rs` |
| Names typed for a phone follow the rule the link applies to suggested names (`vesta_core::clean_phone_name`): one that would be changed by it (invisible or text-reordering characters, control characters, too long) is `422 invalid_name` | `vesta-core` `pairing.rs`, `phones.rs`, `vesta-link` `store.rs` | unit tests; `tests/phones.rs` |
| `vesta-hubd --dev --data-dir` marks the folder `DEVELOPMENT-ONLY`; a hub with sign-in on refuses it, and `--dev` refuses a folder that a real hub used | `apps/hubd` | unit test |
| The panel asks for the PIN with the same pad before removing or renaming someone who lives here (and for a new one first when none exists); "Undo" in the same flow does not ask again. The pad works from a keyboard and announces how many digits were entered; after `429` its countdown comes from `Retry-After` on the panel's own clock | `web/src/phones` | `phones-store.test.ts`, `live/phones.test.ts`, `e2e/phones.e2e.ts` against `vesta-hubd --dev`; the pad's keyboard and announcements were checked by hand in a browser (there are no component tests) |

**Recovering a forgotten or unreadable PIN.** Nothing at the panel resets it, on purpose. The owner, with the hub's own storage:
- **Headless hub (`vesta-hubd --data-dir DIR`, or `--home DIR`: the same folder):** stop the hub, run `vesta-hubd clear-settings-pin --data-dir DIR` (it refuses while a hub holds the folder), start it again, and choose a new PIN on the panel ("Add a phone", "Someone who lives here"); every admin is told. After a downgrade, starting the newer version again is enough: the newer file was left untouched.
- **Desktop app (`--features hub`):** quit the app and run the same command on the app's data folder (on macOS `~/Library/Application Support/com.usevesta.app`).
- **Wall tablet (Android):** the file is in the app's private storage, which nobody at the panel can reach, so there is no reset today short of clearing the app's storage in Android's settings, which removes the whole home (its devices, its phones and its key: every phone has to be added again). After a downgrade, reinstalling the newer version is enough. A developer with a debug build can reach the folder with `adb shell run-as com.usevesta.app`. Setting a new PIN from an admin phone comes with approval on an admin phone (v1.1).

Until then a home that cannot check its PIN keeps working: guests can be added and removed, and everyone keeps using the home.

### Known gaps in what is implemented
- **Saves run on the async executor, under the one lock.** Adding, renaming and removing a phone, and the periodic save (at most once a minute when nothing fails), write and fsync `clients.json` while holding the lock the handshake hook also takes. The per-connection writes are gone; moving the rest to a blocking thread is not done.
- **The directory fsync after a rename is not tested** (it needs a power cut), and the lock is an advisory OS lock: it stops a second hub, not another program that writes the file.
- **The handshake bounds are not load-tested**: there is no test that stalls 64 handshakes from several sources.
- **A guest's end, seen from the Hub,** takes up to a second (the Hub's check of open streams; the link's own tick hangs the guest up within half a second). Removal is announced by the link and takes effect at once on both sides.
- **The stream limits are per Hub, in memory**: 16 per phone and 128 in all. They are not load-tested beyond one phone filling its 16.
- **The settings PIN on a tablet is a `0600` file**, not yet wrapped with an Android Keystore key; its hash cannot survive an offline search (at most 10⁸ PINs) by someone who copies it.
- **A full or read-only disk makes the PIN unusable** (a guess that cannot be saved is not checked) until there is room again. Fail closed, but it also stops the household.
- **The lock across a restart trusts the wall clock**: a clock set ahead while the hub is off ends a lock early (the count still stands, so the next wrong PIN locks for twice as long).
- **Admin phones are asked for the PIN too**, for adding, renaming and removing anyone who is not a guest: the routes do not tell the panel from an admin phone yet. Whether an admin phone's own key should count as the approval is open.
- **The panel cannot change the PIN yet**: `PUT /api/v1/settings-pin` with the current one works, but there is no screen for it; the panel only chooses the first one.
- **A name with a joined emoji** (zero-width joiners) is refused when typed, the same rule the link applies to suggested names.
- **Phone proxy:** a request body that trickles in is not timed out (only its size is bounded, and the number of connections). An idle kept-alive connection from the WebView is closed after 10 s; a client that reuses it without checking gets a reset (browsers check and open a new connection). A request sent on a kept stream the home has just closed fails once with `502` (a request the stream never took is sent again on a new one).
- **What survives a restart of the home, and what does not.** A home that comes back on the **same IP address** is found at its cached addresses: it listens on the same port (`link.json`), and phones keep trying with backoff. A home whose **IP address changes** (a new DHCP lease, a new router), or that had to take another port, is found **by name on the home network** when it is announced and the phone looks it up ([above](#finding-the-home-again-on-the-home-network)). Checked by hand with `vesta-hubd --dev --data-dir` and the `phone` example built with `mdns`: with the old port held by another program, the hub came back on a new one and the phone was connected again about 10 s later, same session, still paired; most of that is the attempt at the old address timing out (`ProxyOptions::connect_timeout`). Still not found: **away from home** (v1.1); by an **iOS** phone (not built); a home run by the **tablet app** until it announces itself (`LinkOptions::announcer`, the tablet side); by phones added **before homes carried a secret**, or before a damaged `lookup.key` was replaced, until they are added again. The phone's app looks up (`ProxyOptions::finder`, desktops and Android, with a multicast lock while it is on screen), not exercised with a real address change.
- **Someone on the home Wi-Fi can slow a lookup down**: answering first for the name with many wrong addresses can crowd the home's own out of the 16 a phone tries (or out of the moment the lookup listens). That only delays the phone, never connects it elsewhere; the same person can disturb the home network in plainer ways (ARP spoofing).
- **Following a new address** rests on iroh's network monitor, which was not exercised with a real change of interface address: the test feeds addresses through the channel the monitor feeds.

### Not implemented yet
- The hub's `identity.key` is a `0600` file, not yet wrapped with an Android Keystore key. (Phones: [The phone's app](#the-phones-app).)
- The phone's app on iOS (see [The phone's app](#the-phones-app)), the Local Network permission explainer, the domain verification files for opening the app from the phone's camera, and OS keystores on Windows and Linux.
- Finding the home again on iOS (a Swift `Finder` over Bonjour, and the open question about `NSBonjourServices`), and in the app shell on Android (the `MulticastLock`, `LinkOptions::announcer`, `ProxyOptions::finder`): see [Finding the home again](#finding-the-home-again-on-the-home-network).
- Changing a phone's role from the panel (there is no API for it yet; pairing again with a higher role, removal and guest expiry do close connections). The Hub does not depend on that: it looks the role up for every request and every WebSocket message.
- Choosing what a guest may use ("only what the admin allowed"): see Differences.
- A source of trustworthy time. The hub only notices that its clock went back; it cannot tell a clock that is wrong but ahead.
- Everything in v1.1: relays and DNS lookup, invite links, approval on an admin phone, hub key backup, "Replace <home>".

## Implementation plan
1. **`vesta-link` (v1, LAN only, relays off):**
   - Hub identity and client store (`clients.json`).
   - Pairing window with rotating S and `vesta/pair/1`, with the hook checks.
   - `vesta/api/1` accept loop serving the hub router per stream.
   - Client-side pairing and the reverse proxy.
   - Tests with two in-process iroh endpoints (no relays, no internet), covering: wrong, used and rotated S; a closed window; 0-RTT refused; role changes closing connections; Origin/Host/cookie checks in the proxy.
2. **Panel UI:**
   - "Add a phone": role picker, settings PIN, rotating QR, "Added · Undo".
   - A list of phones with "Remove".
   - The "Someone else used this code" state.
3. **App:**
   - QR scanning (system camera link and in-app scanner).
   - Keystore storage per platform, with backup exclusion.
   - Local Network permission explainer and recovery screen.
   - The home list.
4. **v1.1:** relays and DNS lookup for away from home, invite links, admin approval and addition notifications through ntfy, and hub key backup.

## Open questions
- **Remote video when no direct path exists.** Three candidates:
  - WebRTC with STUN;
  - a local TURN shim over the iroh connection;
  - a fallback stream through the tunnel.

  To be decided in the doorbell spike (v2).
- **Admin approval before push notifications exist (v1).** The settings PIN on the panel is the v1 mechanism; approval on an admin phone arrives with v1.1.
