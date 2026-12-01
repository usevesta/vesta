# Local session

How the panel proves to its **local endpoint** that it is the panel. The local endpoint is the
Hub on the wall tablet (and on a desktop running the app with `--features hub`), and the
`vesta-link` proxy on phones (see [Phones](#phones)). Code: `crates/vesta-hub/src/auth.rs`
(sessions), `crates/vesta-hub/src/assets.rs` (UI serving), `apps/tauri/src-tauri/src/{hub,panel}.rs`
(the shell), `crates/vesta-link/src/proxy/` (the phone's proxy).

## Why loopback is not enough

The endpoint only listens on `127.0.0.1`, but loopback is shared by **every program on the
device**: any other app on the Android tablet, any process on a desktop, and any web page open
in a browser on that machine (it can `fetch` and open WebSockets to `127.0.0.1`). The API opens
doors, so "the request came from this machine" proves nothing.

## The mechanism

1. **One origin.** The endpoint serves the UI and the API on the same origin
   (`http://127.0.0.1:<port>`), so the frontend uses same-origin relative URLs and is identical
   on every target.
2. **One-time login code.** The embedding shell asks the Hub for a code: 128 bits from the OS
   CSPRNG, base64url, single use, valid for 60 s. At most 8 are pending at once.
3. **Redeem.** The shell points the panel window at `GET /api/v1/session?code=…`. The Hub
   compares the code in constant time against the pending ones, removes it, creates a 256-bit
   session and answers `303 → /` with
   `Set-Cookie: vesta_session=…; HttpOnly; SameSite=Strict; Path=/` (no `Secure`: plain
   loopback HTTP), `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. Failures are a
   bare `401`.
4. **Every API route needs the session** on the loopback listener, the WebSocket included,
   except `/api/v1/health` and the redeem route. Without a valid cookie: `401`, no details.
5. **Exact origins.** Cookies ignore ports (RFC 6265 §8.5) and `SameSite` treats
   `127.0.0.1:3000` and `127.0.0.1:8080` as the same site, so a cookie alone would let a page
   served by *another* local server use the session. A session is therefore only honoured when
   `Host` and, if present, `Origin` are exactly one of the allowed origins: the Hub's own
   (`http://127.0.0.1:<port>`, `http://localhost:<port>`) plus origins configured explicitly
   (`HubOptions::allowed_origins`, e.g. the Vite dev server). Anything else is `403`.
   Browsers always send `Origin` on cross-origin requests and on WebSocket handshakes.
6. **Identity.** An identity layer decides who is calling and inserts an
   `Identity { kind, role }` request extension; handlers never read cookies. On the loopback
   listener that is the session layer (`LocalPanel`, always `Admin`; `Dev` with
   `ApiAuth::Disabled`). Paired phones get theirs from the link instead (below).
7. **Authorization.** What an identity may do is decided in one place, `crates/vesta-hub/src/access.rs`,
   from its role: admins everything; members everything except settings; guests everything except
   settings and sensitive commands. Settings are every route except reading the devices, the
   dashboard and the WebSocket (an allow-list: a new route is for admins until listed). WebSocket
   commands are checked one by one.

## Paired phones

A phone's app reaches the Hub through the link (`docs/architecture/pairing.md`), not through
loopback. Each stream it opens is served the same API routes by `crates/vesta-hub/src/tunnel.rs`,
with none of the loopback parts above:

- **No session, no cookie.** The link has authenticated the connection with the phone's key; a
  cookie sent on a stream is ignored, and the login route is not there.
- **No `Host`/`Origin` checks.** They protect the loopback listener from other programs and web
  pages on the same device; on a stream they say nothing about who is calling, so authorization
  never relies on them. (The phone's own proxy checks them against its WebView.)
- **No UI.** The app serves its own, byte for byte the same as the panel's.
- **Identity:** `IdentityKind::Phone { id }` (the phone's opaque id, set by the Hub for the stream,
  never read from a header) with the phone's role **looked up for every request**. A phone that is
  no longer part of the home gets `401 not_paired` and the stream is closed.

| Route | Admin | Member | Guest |
|---|---|---|---|
| `GET /api/v1/health`, `/devices`, `/dashboard`, `/ws`, `/home` | yes | yes | yes |
| WebSocket commands | all | all (sensitive ones with `confirmed: true`) | everyday ones only |
| Every other route (dashboard edits, phones, pairing, PIN, "connect an app", naming the home and finishing its first run) | yes | `403 not_allowed` | `403 not_allowed` |

Sessions live in memory (at most 32; the oldest is dropped). A restart signs everyone out and
the shell signs the panel in again on launch. No secret ever reaches JavaScript: the cookie is
`HttpOnly` and the code is spent by the time the page runs.

## Who uses it

| Runner | Sign-in |
|---|---|
| The app, release (`--features hub`) | Binds `127.0.0.1` (last run's port if free, so the origin and per-screen settings survive restarts; any free port otherwise), serves the embedded `web/dist`, opens the window at `http://127.0.0.1:<port>/api/v1/session?code=…`. |
| The app, `pnpm tauri dev` | The Hub listens where Vite proxies `/api` (`127.0.0.1:8181`, or `VESTA_HUB_ORIGIN`) and allows exactly the dev server's origin (`http://localhost:1420`); the window opens `http://localhost:1420/api/v1/session?code=…` through the proxy, with hot reload. |
| `vesta-hubd` | Logs a one-time sign-in URL at start-up (like Jupyter). `--ui web/dist` serves the UI on the hub's own origin; `--allow-origin http://localhost:5173` lets the Vite dev UI use a session. |
| `vesta-hubd --dev` | `ApiAuth::Disabled` (below). |
| The phone's app (built without `hub`) | Its proxy (`127.0.0.1`, the port of the last run when free) serves the embedded UI; the window opens the proxy's one-time URL, and again with a fresh one whenever the proxy switches homes (which ends every session). IPC for the exact proxy origin, the phone commands only ([Phones](#phones)). |
| A paired phone (the app with the hub, `vesta-hubd --home` or `--data-dir`) | None on the Hub: the link authenticates the connection, and the role comes from the list of phones (see [Paired phones](#paired-phones)). `--dev` does not change what a phone may do. |

## The app shell

- The window may only navigate within the origin it opened; new windows are refused.
- Its page gets Tauri IPC for the kiosk commands (`kiosk_*`) and nothing else. For the Hub's
  page, which Tauri treats as a remote origin, that capability is added at runtime for the
  **exact** origin the shell just bound (`http://127.0.0.1:<port>`), never a pattern such as
  `http://127.0.0.1:*`. On Android the page reaches the shell through the WebView's
  `postMessage` bridge, which reports the sender's origin, and Tauri checks the same capability.
- On Android, plain HTTP is allowed only to `127.0.0.1` and `localhost`, in debug and release
  builds (a network security config in `apps/tauri/plugins/panel`); every other host needs TLS.
  The remembered port lives in the app's private data folder (`/data/user/0/org.usevesta.app/`).
- On Android the Hub may run before the panel opens: its foreground service starts it when the
  tablet has started and after Android restarted the process, without the panel. The panel then
  signs in to that Hub (one per process), on its origin, with a fresh one-time code, exactly as
  if it had started it ([`android-hub.md`](android-hub.md)).
- On Android the Hub outlives the panel's window: a foreground service keeps the process
  running, and when Android destroys the window (the task swiped away from Recents, the panel
  moving to the tablet's Home screen) the shell opens a new one when an activity comes back,
  signed in with a **fresh** one-time code on the same origin
  ([`android-hub.md`](android-hub.md)). Each reopened window has a new label (`main-1`,
  `main-2`, ...): the WebView layer keys a window's IPC by its label and drops the old window's
  handlers whenever Android gets round to destroying it, possibly after the new one exists. The
  kiosk capability names `main` and, on Android only, `main-*`, still for the exact origin.
  The old WebView stays in memory until the process ends (wry does not destroy it on Android),
  which happens rarely on a wall panel. When Android rebuilds the activity for a configuration
  change (navigation mode, font or display size), the window stays but its WebView reloads its
  first, spent sign-in link: the shell then loads a fresh one into it.
- The UI's `Content-Security-Policy`: `default-src 'self'; script-src 'self'; style-src 'self'
  'unsafe-inline'` (UI libraries insert `<style>` elements); `connect-src 'self'` plus, in the
  app, Tauri's IPC transport (`ipc:`, `http://ipc.localhost`); `object-src 'none'; base-uri
  'none'; form-action 'none'; frame-ancestors 'none'`. Plus `X-Content-Type-Options: nosniff`
  and `Referrer-Policy: no-referrer`. Tauri's own CSP for `tauri://` is off: the Hub serves the
  page and sends the policy.

## Phones

On a phone the local endpoint is the `vesta-link` proxy (`PhoneProxy`, feature `client`), and it
gives the phone's WebView the same guarantees the Hub gives the wall panel:

- It listens on `127.0.0.1` only and serves the bundled UI itself, with the same headers. The
  frontend is the same build as on the panel; no page or script from a home ever reaches the
  WebView.
- The same sign-in: the app asks the proxy for a one-time code (`PhoneProxy::login_url`, 128
  bits, single use, 60 s), opens the WebView at `/api/v1/session?code=…`, and the proxy answers
  that route itself (it is never forwarded) with the same `HttpOnly; SameSite=Strict` cookie and
  `303 → /`.
- The same checks: exact `Host` and `Origin` (the proxy's own origin, port included, plus
  origins configured explicitly) on every request, WebSocket upgrades included (`403`
  otherwise), and the session cookie on every `/api/*` request (`401`). One check more than
  the Hub: an `/api/*` request the browser marks as started by another site (`Sec-Fetch-Site:
  same-site` or `cross-site`) is refused, since a page on another local port that navigates
  the browser to an API URL sends the cookie and no `Origin`. Then the cookie is
  stripped and the request travels to the active home over the encrypted link; the home learns
  who is calling from the phone's key, never from a cookie.
- What comes back is filtered: a short list of headers, harmless content types only, and a
  sandboxing `Content-Security-Policy` on every answer, so a hostile home (a malicious QR
  sticker) cannot set cookies on the app's origin, redirect it or run code there.
- **One home at a time.** Cookies ignore ports, so a second home on a second port would share
  the cookie anyway. Switching homes ends every session and every open connection, the
  WebSocket included; the app signs the WebView in again.

The session code is a copy of the small part of `auth.rs` the phone needs (phones build without
the Hub); the two should become shared code. The phone's app (`apps/tauri/src-tauri/src/phone`)
is this on a phone; a phone on a computer, without the app, is the `phone` example of
`crates/vesta-link` (see the README).

The phone's page gets Tauri IPC for the proxy's exact origin (`http://127.0.0.1:<port>`, never a
pattern) and only for the phone commands (`phone_state`, `phone_join`, `phone_show`,
`phone_remove`, `phone_dismiss`), plus on Android and iOS five commands of Tauri's barcode scanner
(camera permission: check, ask, open the app's settings; scan; cancel). Not the kiosk commands:
a phone is not a wall panel. Navigation away from that origin is refused.

## `ApiAuth::Disabled`

No authentication: every request to the loopback listener that passes the local-only guard
(local `Host`, local `Origin`) acts as an admin. Paired phones keep their own roles. It exists only for the development loop (`vesta-hubd --dev`, the
end-to-end tests) and is never the default; the Hub logs a warning when it is on. On a machine
running a `--dev` hub, any program and any local web page can control the simulated home.

## Threats

| Threat | Outcome |
|---|---|
| Another app or process on the device calls the API | No cookie: `401`. Only `/api/v1/health` answers. |
| A web page from the internet, in a browser on the same machine | Cross-site: the `SameSite=Strict` cookie is not sent; the local-only guard also refuses foreign `Origin`s. |
| A page served by another local server (`http://127.0.0.1:3000`) | Same site for cookies, but not an allowed origin: `403`. |
| DNS rebinding (`attacker.example` resolving to `127.0.0.1`) | Non-local `Host`: `403` (local-only guard). |
| Guessing a code or session | 128/256 bits from the OS CSPRNG, constant-time compare, codes single use and short-lived. |
| The code leaking from the URL | Single use and spent before the page runs; `Referrer-Policy: no-referrer`; `Debug` never prints it. `vesta-hubd` logs it on purpose, for whoever can read its logs. |
| Script injection in the panel | `script-src 'self'`; the cookie is `HttpOnly`. |
| Port squatting by a local app | The shell only ever opens the port it bound itself; a taken port just means another free one. |
| A desktop browser sending the cookie to other local servers it visits on the same host | Possible with `vesta-hubd` in a desktop browser (cookies ignore ports). Not in the app: its webview has its own cookie store and cannot leave the panel's origin. |
| Another app on a phone calls the proxy | No cookie: `401`, and nothing reaches the home. |
| A home the phone was tricked into joining (a malicious QR sticker) | Its answers cannot set cookies, redirect, or run as a page on the app's origin (filtered headers and types, `sandbox` policy); switching away from it ends its sessions and sockets. |
| Malware with the user's privileges reading the app's memory or webview storage | Out of scope: it already controls the device. |
