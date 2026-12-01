# Inviting someone who isn't here

Status: **design, revised after an adversarial review; decided by the owner on 2026-11-30, every decision as recommended ([Decisions](#decisions-taken-by-the-owner-2026-11-30)); being built, one pull request per step of [the plan](#8-the-implementation-plan).** Step 1 (`vesta-link`: the link, the door, the exchange and the phone's side) and step 2 (the hub's routes, notices and the PIN changed only at the panel) are built ([as built](#8-the-implementation-plan)). Invitations stay **off in every build** (`HubOptions::invitations`) until step 5, so no household can make one. **Nothing a household can use exists before step 5, and until then nothing in how pairing behaves changes.** It answers one question the owner asked about [`away-from-home.md`](away-from-home.md): *"Imagine we want to invite someone who is not at home."* This document lets an admin invite a person who is somewhere else, and lets that person join and use the home without ever having been there. It changes `AGENTS.md` rule 8 ([section 6](#6-the-new-wording-of-rule-8)): the owner accepted the new wording, and it goes into `AGENTS.md` in step 5, the pull request in which invitations become usable, so that the rules and the code agree at every commit. The decisions are listed at the end, followed by the adversarial review and its answers and the corrections found once the home's endpoint for away was built. Statements about iroh say where they were verified ([Sources](#sources-what-was-verified-and-where)).

## Why this needs a design
Today's rules forbid it on purpose:
- **`AGENTS.md` rule 8.** "Pairing is accepted only over a direct (non-relayed) path. Physical presence is required but not sufficient…" Invite links are named only for "devices without a camera", and they are admin-approved.
- **[`pairing.md`](pairing.md), "Phones or computers without a camera"** (before this design). Three lines: an admin sends a link through any messenger, it carries the hub key and a single-use secret limited to a role, and the admin approves the first connection with one tap.
- **[`away-from-home.md`](away-from-home.md), section 6.** Adding a phone stays home-only: invite links "collide with this rule and need their own design" if they are to work from away.

Three things make it hard. A link sent through a messenger is seen by more than the person it is for. A phone that has never been home has nothing the home knows. And the home ignores everyone who is not one of its phones before the handshake, which is exactly what keeps strangers out.

## What is already decided
Not reopened here; the design is built on it.
- **Reaching the home away from home** ([`away-from-home.md`](away-from-home.md)):
  - nothing is published, and phones learn the home's relays from the home;
  - the home has two endpoints with the same key: the one on the home network, which never has a relay, and a second one for away, with the home's relays (built, #36: `host/away_endpoint.rs`);
  - the gate ignores every relayed sender that is not one of the home's current phones, before any handshake (built: `crates/vesta-link/src/host.rs`, `arrival`, `Pools`);
  - pairing with the code on the panel is refused off the home network, in the hook (`may_pair`), and the endpoint for away does not even offer it (it accepts `vesta/api/1` only).
- **The owner's decisions in that design** (2026-11-30, recorded there): the home can be reached away from home by default (decision 2); guests can use the home from away (decision 3); sensitive commands work from away (decision 4), behind the phone's biometric prompt, **biometrics only** (no phone code as a fallback).
- **This design's six decisions** (the owner, 2026-11-30, all as recommended; [below](#decisions-taken-by-the-owner-2026-11-30)).
- **[`pairing.md`](pairing.md):**
  - roles (admin, member, guest until a date) fixed by the home, never asked for by the phone;
  - a key per home, made on the phone and never sent anywhere;
  - every addition announced to admins;
  - removal takes effect at once;
  - the settings PIN, its saved count of wrong guesses and its lock.

## The design in one paragraph
An admin, from their phone wherever they are (or from the panel), with the settings PIN, invites a person by name as someone who lives here or as a guest until a date, and sends the invitation the way they usually write to that person. The invitation is a link to the same pairing page as the code on the panel. Its secret travels after `#`, so no robot that fetches the address ever receives it, and the page only explains how to install VESTA. **It never carries the home's own key.** It names a door of its own: an iroh endpoint with a fresh key, which the home opens for that one invitation. The door is reachable only through the home's relays and has no network address at all, so nobody who reaches it learns where the home is. The phone that opens the invitation makes its own key for the home and proves, inside the encrypted connection to the door, that it holds the secret. The first phone to ask to join owns the invitation: it is spent. That phone then shows a six-digit number. Each side's share of the number is fixed before the other's is seen, and neither side ever runs the exchange twice. The phone is let in only when an admin, with the PIN, types that number, which the invited person reads out over a call. Every step is announced on the panel and to every admin phone, and kept until each has seen it. Only once it is let in does the phone receive the home's key, its relays and its lookup secret, over a connection made with its own key. From then on it is one of the home's phones like any other, and the door closes for good. The home's own gate does not change, and neither does the code on the panel.

## 1. The story, for the two people

In the glossary's words; nothing says link, server, relay, IP, port or token. The invitation is "an invitation"; the six digits are "the number". `{{name}}` is what the admin typed for the person, `{{home}}` the home's name, `{{when}}` a date and time in the person's language.

### The admin

**Where.**
- **From an admin's phone, wherever it is.** That is the case the owner asked about: neither of the two people is at home. The phone has a share sheet, so the invitation goes out the way the admin writes to that person anyway.
- **From the panel**, with the same steps. A wall tablet usually has nothing to send messages with, so the panel offers "Send" (the system's share sheet) only when the device has one, and "Copy" on a computer acting as the panel. It **never shows an invitation as a code to scan**: the code on the panel is for people who are there, and scanning an invitation with a phone's camera would open it on that phone.
- **Only while the home can be used away from home.** The invitation's door is reached through the home's relays. If an admin has switched "Use it away from home" off, the panel and admin phones say how to turn it on instead. Switching it off cancels the open invitations.
- **Guests too.** The owner decided that guests can use the home from away (`away-from-home.md`, decision 3; `GuestReach::Anywhere`, the default), so "A guest" is offered. The other setting (`GuestReach::AtHome`) stays in the code, unsurfaced; a home set to it refuses guest invitations, since its gate would ignore an invited guest before the handshake.

**Steps.** Every step is in the "Add a phone" flow the panel already has (`web/src/phones`), with one new choice at its start.

| Step | English | Spanish |
|---|---|---|
| The choice, under "Add a phone" (admins only) | "Invite someone who isn't here". "They get a message, and use your home from their phone wherever they are." | "Invitar a alguien que no está aquí". "Recibe un mensaje y usa tu casa desde su móvil, esté donde esté." |
| The home is for use at home only | "To invite someone who isn't here, first turn on Use it away from home in Settings." | "Para invitar a alguien que no está aquí, activa antes Usar fuera de casa en los ajustes." |
| The settings PIN, always, on the panel and on a phone ([decision 4](#decisions-taken-by-the-owner-2026-11-30)) | "Enter the settings PIN". "Only people who know it can invite someone." | "Escribe el PIN de ajustes". "Solo quien lo sabe puede invitar a alguien." |
| Who | "Who is it for?", a name ("Their name"; e.g. "Sam") | "¿Para quién es?", un nombre ("Su nombre"; p. ej. "Sam") |
| As what | "Someone who lives here" ("Can use everything in the home."), or "A guest" ("Only for a while. It stops working by itself."), then "Until when?" (Tonight, Tomorrow night, One week, as today; never more than 31 days) | "Alguien de casa" ("Puede usar todo en casa."), o "Un invitado" ("Solo por un tiempo. Deja de funcionar solo."), luego "¿Hasta cuándo?" (como hoy; nunca más de 31 días) |
| No admin from away ([decision 3](#decisions-taken-by-the-owner-2026-11-30)), one line under the choices | "To let someone change settings, add their phone at the wall panel." | "Para que alguien pueda cambiar ajustes, añade su móvil en la pantalla." |
| Send | "Send the invitation to {{name}}". "Send it the way you usually write to them. It works for one phone, until {{when}}." Buttons "Send" and "Copy" | "Envía la invitación a {{name}}". "Envíasela por donde le escribas normalmente. Sirve para un solo móvil, hasta {{when}}." Botones "Enviar" y "Copiar" |
| The message the share sheet starts with (the person sending can change it) | "You're invited to use a home with VESTA. Open this on your phone. It works once, until {{when}}." and the invitation on its own line | "Te invitan a usar una casa con VESTA. Ábrelo en tu móvil. Sirve una sola vez, hasta {{when}}." y la invitación en su propia línea |
| In the list of phones, until it ends | "{{name}} · invited, until {{when}}", with "Cancel the invitation" | "{{name}} · invitación hasta {{when}}", con "Cancelar la invitación" |
| Too many open | "You can have 4 invitations open at once. Cancel one first." | "Puedes tener 4 invitaciones abiertas a la vez. Cancela una antes." |

The message names neither the home nor the person: it stays in chat histories and backups after the invitation is spent ([section 2](#who-learns-what)).

**When a phone answers** (the claim, [section 4](#the-exchange-vestainvite1)). Every admin sees it: on the panel, on every admin phone with the app open (live), and on the others the next time they open the app. The notice never says *who* answered: the home cannot know, and saying "{{name}}" would prime the admin to believe it.

| When | English | Spanish |
|---|---|---|
| A phone answered the invitation | "A phone opened {{name}}'s invitation". "Before letting it in, call {{name}} and ask for the number they see on their phone." Buttons "Enter the number" and "Don't let in" | "Un móvil ha abierto la invitación de {{name}}". "Antes de dejarlo entrar, llama a {{name}} y pídele el número que ve en su móvil." Botones "Escribir el número" y "No dejar entrar" |
| The settings PIN, then the number pad (on the panel too, [decision 4](#decisions-taken-by-the-owner-2026-11-30)) | "The number on {{name}}'s phone" | "El número que ve {{name}} en su móvil" |
| A wrong number (3 tries; a wrong PIN does not count as one) | "That's not the number on {{name}}'s phone. Ask again. If they see a different number, or none, don't let this phone in." | "Ese no es el número del móvil de {{name}}. Pregúntale otra vez. Si ve un número distinto, o ninguno, no dejes entrar a este móvil." |
| The third wrong number | "This phone wasn't let in. If {{name}} still wants to join, send a new invitation." | "Este móvil no ha entrado. Si {{name}} aún quiere unirse, envíale otra invitación." |
| Let in | "{{name}} can now use {{home}}" | "{{name}} ya puede usar {{home}}" |
| A second phone tried | "Someone else tried to use {{name}}'s invitation". "Only the first phone that opened it can be let in, and only with the number on {{name}}'s phone. If {{name}} says someone else used it, don't let anyone in, and send a new invitation." | "Otra persona ha intentado usar la invitación de {{name}}". "Solo puede entrar el primer móvil que la abrió, y solo con el número del móvil de {{name}}. Si {{name}} te dice que otra persona la usó, no dejes entrar a nadie y envíale otra invitación." |
| The invitation ended unanswered | "{{name}}'s invitation ended without being used" | "La invitación de {{name}} ha terminado sin usarse" |
| In the list of phones, afterwards | "Joined from away · invited from {{phone}}" | "Se unió desde fuera · invitado desde {{phone}}" |
| Removing a phone that invited others | "{{phone}} invited {{count}} phones. Remove them too?" (and its open invitations are cancelled either way) | "Desde {{phone}} se invitó a {{count}} móviles. ¿Quitarlos también?" (y sus invitaciones abiertas se cancelan igualmente) |

`{{phone}}` is the inviting phone's name in the list ("Alex's phone"), or "the wall panel" / "la pantalla". "Don't let in" and "Cancel the invitation" need no PIN: they only take access away, and they are announced.

### The invited person

**Without VESTA on the phone.** The message's link opens the pairing page in the browser. The page is static, with no scripts (`Content-Security-Policy: script-src 'none'`, [`pairing.md`](pairing.md), "QR payload"). It cannot read the invitation, so it can only say what to do, in both languages on one page:

| English | Spanish |
|---|---|
| "You've been invited to use a home with VESTA." "1. Install VESTA on this phone." (the store's badge for the phone) "2. Go back to the message and open the invitation again." "If VESTA doesn't open when you do: copy the invitation, open VESTA and tap I have an invitation." | "Te han invitado a usar una casa con VESTA." "1. Instala VESTA en este móvil." "2. Vuelve al mensaje y abre otra vez la invitación." "Si VESTA no se abre al hacerlo: copia la invitación, abre VESTA y toca Tengo una invitación." |

There is no "deferred" opening (the store remembering the invitation for the app): that would need the page to read the secret, or a service of the project's to keep it. The second tap is the cost.

**With VESTA.** The system opens VESTA with the whole link (Android: the intent's data, as for the code today, `PairingLinks.kt`; iOS: the universal link, once the domain serves its file, [`pairing.md`](pairing.md), "Opening the app from the phone's own camera"). Without the domain's verification files, or when the system opens the browser anyway, the person uses "I have an invitation" on VESTA's first screen and in "Add another home", which pastes it. **Nothing goes out before the person taps "Open"**: any web page can make the system open such a link, and opening it reaches relays the link names.

| When | English | Spanish |
|---|---|---|
| VESTA was handed an invitation | "You have an invitation to use a home with VESTA. Open it?" Buttons "Open" and "Not now" | "Tienes una invitación para usar una casa con VESTA. ¿Abrirla?" Botones "Abrir" y "Ahora no" |
| VESTA asks the invitation's door what it is for (nothing is used up yet) | "One moment…" | "Un momento…" |
| What it is for | "Join {{home}}?" "You're invited as someone who lives there." or "You're invited as a guest, until {{when}}." Buttons "Join" and "Not now" | "¿Unirte a {{home}}?" "Te invitan como alguien de casa." o "Te invitan como invitado, hasta {{when}}." Botones "Unirme" y "Ahora no" |
| Waiting (after "Join"; the invitation is now this phone's) | "Waiting to be let in". "Call the person who invited you and read them this number:" **"481 273"** "You can close VESTA. It checks again when you open it." | "Esperando a que te dejen entrar". "Llama a quien te invitó y léele este número:" **"481 273"** "Puedes cerrar VESTA. Lo vuelve a comprobar al abrirlo." |
| Let in | "{{home}} is ready", then "Show {{home}}" (as today) | "{{home}} ya está en este móvil", luego "Ver {{home}}" (como hoy) |
| Not let in (an admin said no, or three wrong numbers) | "{{home}} didn't let this phone in". "Ask the person who invited you to send a new invitation." | "{{home}} no ha dejado entrar a este móvil". "Pide a quien te invitó que te envíe otra invitación." |
| Another phone answered it first | "Someone else used this invitation". "Tell the person who invited you. They can send you a new one." | "Otra persona ha usado esta invitación". "Díselo a quien te invitó. Puede enviarte otra." |
| The exchange broke off, or the door answered something that does not add up ([section 4](#the-exchange-vestainvite1)) | "This invitation didn't work". "Ask the person who invited you for a new one." | "Esta invitación no ha funcionado". "Pide a quien te invitó que te envíe otra." |
| Ended (its time is in the invitation, so the phone knows without asking) | "This invitation has ended". "It worked until {{when}}. Ask for a new one." | "Esta invitación ha terminado". "Servía hasta {{when}}. Pide otra." |
| No answer (cancelled, or the home has no internet, or it is off) | "Can't reach the home that invited you right now". "This phone keeps trying. The invitation may have been cancelled, or that home may have no internet right now." | "Ahora mismo no se puede conectar con la casa que te invitó". "Este móvil lo sigue intentando. Puede que hayan cancelado la invitación o que esa casa no tenga internet ahora." |
| This phone already uses that home | "This phone already uses {{home}}". "This invitation is for someone else. If you made it, send it to them." | "Este móvil ya usa {{home}}". "Esta invitación es para otra persona. Si la has hecho tú, envíasela." |
| A damaged invitation | "This invitation is damaged. Ask for it to be sent again." | "Esta invitación está dañada. Pide que te la vuelvan a enviar." |
| Made by a newer VESTA | "Something needs an update" (as today) | Como hoy |

A cancelled invitation and a home with no internet look the same from outside: in both, nothing answers. Telling them apart would mean answering strangers, and the door does not ([section 4](#what-is-left-when-the-invitation-closes)).

### What the others are told, and where
There are no push notifications yet (ntfy is v1.1, `ROADMAP.md`), so "announced to admins" has to work without them:
- **The home keeps a list of notices** (`notices.json` in its folder): invitation made, answered, a second phone tried, let in, not let in, ended unused, cancelled. Each says by which phone or the panel, for whom and when.
- **Each viewer has its own "seen" mark**: the panel, and each admin phone by its key. Marking a notice seen on one never clears it on another, so a thief with an admin's phone can clear that phone's own notices and nobody else's.
- **The panel shows unseen notices on its main screen** as a quiet banner, not only inside Settings, until someone there taps "Seen". This is where the people at home see what was done from away. "Seen" needs no PIN; the notices stay listed under Phones for 30 days whatever anyone taps.
- **Admin phones** get them live while the app is open (the WebSocket's `pairing_alert` grows these kinds) and as a list the next time it opens.
- **With ntfy later**, the same notices are also pushed. Nothing here waits for it. The design is [`notifications.md`](notifications.md): a notification is a pointer to a notice, never a replacement for one.

## 2. The invitation: what it is, and who sees it

### The link
```
https://<pairing domain>/p#<base64url(payload)>
payload = 2 (1 byte)
        ‖ the invitation's door: its endpoint id (32 bytes)
        ‖ the invitation's secret (16 bytes)
        ‖ when it can no longer be answered: Unix minutes (4 bytes, big endian)
        ‖ the home's relays, in `away::RelayList`'s payload form:
          their number (1 byte; 1 to 6 here)
          ‖ for each: its length (1 byte) ‖ host[:port], the port only when not 443 (ASCII)
```
- **The same domain and path as the code** (`/p`): the page and the server behind it cannot tell an invitation from a code, and the phone's link filter needs no change. **Payload version 2** says it is an invitation.
- **At most 201 bytes**, the longest version 1 payload. An app that knows only version 1 then reads as far as the version and says "Something needs an update" (`PayloadError::UnknownVersion`, `JoinOutcome::Outdated`). A longer payload would be refused before that as damaged, because `from_link` checks the length first; the first pull request also makes it read the version first. Relays are written as `host[:port]` (each is `https://<host[:port]>/`), as many as fit, the one the door is on first. With n0's four relays it is 162 bytes, 216 characters.
- **Its end in whole minutes.** The home rounds the invitation's end down to a minute, so the link and the home agree on it to the second.
- **The secret is in the fragment**, like the code's: a browser never sends what follows `#` in a request ([below](#who-learns-what)).
- **No hub key, no addresses, no home name.** The door's id is a fresh key the home made for this invitation alone, and it dies with it ([section 4](#4-the-invitations-own-door)).
- **The relays** are the home's list ([`away-from-home.md`](away-from-home.md), decision 1: nothing is published, so the invitation hands them over), and the phone dials them only for this invitation. They are read as any list of a home's relays is (`away::RelayList`, [corrections](#corrections-after-the-homes-endpoint-for-away-was-built) 1 and 2):
  - each is `host[:port]`, the host a name or an IP address (IPv6 in brackets), `https://` implied;
  - at most 6 (`MAX_RELAYS`, the home's own limit), and as many as fit in 201 bytes;
  - **at least 1 in an invitation**: a door is reached only through relays. The payload form itself accepts an empty list, as the list's other forms do (empty is how "switched off" is told), so the invitation's reader refuses it.
- **No relay inside a network** ([correction](#corrections-after-the-homes-endpoint-for-away-was-built) 3). Reading the payload form (`RelayList::from_bytes`) applies the rule a phone applies to a list it receives from its home (`RelayList::received`): no private, shared, link-local, loopback or documentation address, no `localhost`, no single-label or local name. A link can therefore never send a phone to a relay inside the network it is on, whichever code reads it. The phone's resolver also keeps only global addresses for a relay's name (`GlobalOnly`, as for plan B), so a name cannot point inside a network either. The one exception is iroh's relay for tests on loopback, in the link crate's own unit tests only.
- **Strict decoding**, as for the code: an unknown version, a truncated or trailing byte, 0 or more than 6 relays, a relay twice, a relay that is not `host[:port]` or that points inside a network, are refused. `Debug` never prints it, and it is never logged.
- **Never a QR code.**

### What the secret is for
The secret proves that a phone holds the invitation. It travels inside the TLS connection to the door named in the same link, as the code's secret travels to the key named in the code (`PairRequest`). So only that door ever sees it, and a door of someone else's, named in a changed link, only ever sees that link's own secret. The home keeps its SHA-256, compared in constant time, and forgets the secret itself, so the home's files cannot be used to answer an invitation.

The phone knocks with **its own key for the home**, made when the person taps "Open" (not one derived from the secret): every request is then proven by TLS to come from that key, and two phones holding the same invitation never share a key at the relay ([section 7](#7-alternatives-and-why-not), the first draft).

### Who learns what
| Who | Learns | Can do with it |
|---|---|---|
| A messenger or mail provider that can read messages (not end to end encrypted, or its server-side backups) | The whole link: the door's id, the secret, the end, the relays' host names (a household's own relay may name it) | What anyone holding the invitation can ([section 4](#who-can-do-what-while-an-invitation-is-open)): answer it first and wait for an admin, who will ask the invited person for the number. Not the home's key, its addresses or its lookup secret |
| An end-to-end encrypted messenger | Nothing of the message | — |
| Link-preview robots (the sender's app or the messenger's servers fetching the address to draw a preview) | `GET /p` on the pairing domain, without the fragment (HTTP never sends it). The same static page for every invitation and every code | Nothing to use up: an invitation is used only by VESTA through the home's relays, never by fetching a page |
| Mail scanners that open links in a sandbox, or rewrite them | The same page; no script runs on it. A rewriter keeps the whole link in its own records, or drops the fragment, which breaks the invitation (the page then has nothing to hand on) | As a provider that reads messages. A broken invitation: "I have an invitation" with the original text, or a new one sent through a messenger |
| The page at the pairing domain (`pair.usevesta.org`, on the project's own domain; a static site, nothing served yet; [`pairing.md`](pairing.md)) | Each browser that opens it: its address, its browser's name, when. Never the fragment, and no script to read it | Count openings; not tell invitations from codes, nor which home. **If whoever serves it were taken over**, a script added to the page could read every invitation opened in a browser before VESTA is installed. So invitations need the domain to be the project's, with the policy sent as a header, before they ship (pull request 4) |
| The invited person's phone | The message in the messenger's history (and its backups), the browser's history if the page was opened there (with the fragment; some browsers sync their history to the browser's account), the clipboard if it was copied | Anyone who later reads those holds a link that is **spent** after the first answer and **dead** after its end: it never names the home, and its door never answers again |
| The admin's phone | The same, in the conversation it was sent from | The same |

**Nothing a robot fetching the address can use up or learn**: the address it fetches has no secret in it, the page is the same for everyone, and an invitation is only ever used through an iroh connection made by VESTA. **What anyone who reads the message can do** is the subject of sections 3 and 4.

### Single use, life, cancelling, how many
- **Single use.** The first phone that completes the exchange ([section 4](#the-exchange-vestainvite1)) owns the invitation. Every later claim, from that same phone too, gets "Someone else used this invitation", and the admins are told. Looking at what it is for does not use it up.
- **How long.** It can be answered for **24 hours** ([decision 5](#decisions-taken-by-the-owner-2026-11-30)). Once answered, it waits for an admin for up to 24 hours from that moment, and a phone let in has until the same end to collect what it needs. That extension helps only the phone that answered: the link itself is spent. Time is the wall clock, never counted as earlier than the latest time the home has seen (as for guests, `store.rs` `observe`), and the monotonic clock as well within a run (as for the window, `window.rs` `Moment`): setting the clock back keeps nothing open.
- **A guest's end** is fixed in the invitation, at most 31 days ahead whatever the PIN. If it comes before the invitation's own end, the invitation ends then.
- **Cancelling.** Any admin, on the panel or an admin phone, from the list of phones, with no PIN (cancelling only takes access away). Its door closes at once. Removing the phone that made it cancels it too, and so does switching "Use it away from home" off.
- **How many.** At most **4 open at once** per home: each is a door, an iroh endpoint with a relay connection.
- **Kept across a restart.** A wall tablet restarts after a power cut or an update; an invitation sent at noon must still work at six. Open invitations live in `invitations.json` in the home's folder (mode `0600`, written atomically and fsynced, like `clients.json`): each door's secret key, the secret's hash, the role and ends and, once answered, the claimant's key, both random values and the count of wrong numbers. A claim is saved **before** the door reveals its value ([section 4](#the-exchange-vestainvite1)). Entries are swept once ended. A damaged file drops them all, and the admins are told.

## 3. Letting the right person in

### What approval is, when the admin who invites is the one who approves
Rule 8 says adding anyone but a time-limited guest needs an admin's approval. With the code on the panel, approval is the PIN typed at the panel while the phone stands in front of it: the PIN says *who may*, presence says *which phone*. From away there is no presence, so this design splits the two:
- **The invitation** says who may: a role and an end, for one person, chosen by an admin with the PIN.
- **Letting in** says which phone: that the one that answered is the person's. That is the second act, and it is what approval means here, even when the same admin does both. It takes the PIN again, on the panel too: anyone in the room can touch the panel, and anyone who saw the message could have answered it.

Without the second act, an invitation is a bearer token: whoever opens it first is in.

### The number
When a phone answers, it and the door each compute **six digits from the exchange** ([section 4](#the-exchange-vestainvite1)): from the door's id, the answering phone's key, and a random value from each side, the door's committed before the phone's is sent. The phone shows its number. The home keeps its own and shows it to nobody. An admin types the number the person reads to them, and the home lets that phone in only if it matches.
- A phone that is not the one the person holds shows a number the person does not see: there is nothing on the person's phone that matches it.
- A link changed on the way (a door of the attacker's in place of the home's) gives the person's phone a number the attacker cannot steer to match the one at the home. Each side's value is fixed before the other's is seen, and **neither side ever runs the exchange twice for one invitation**: the phone never sends a second value, and the door never answers a second claim. So the chance is one in a million, once.
- Six digits, not words: the same on a Spanish and an English phone, and easy to say on a call.

### Three ways to approve, and what each stops
| | A tap on the name ("{{name}} wants to join · Allow") | The number shown on both screens, compared by eye | The number typed by the admin (recommended) |
|---|---|---|---|
| Someone who got the invitation first (a forwarded message, a shared computer, a browser's synced history, a provider that reads messages) and answered it before the person | **Not stopped.** The name is the one the admin typed, and nothing tells the admin which phone answered | Stopped **if** the admin calls the person and compares. Nothing makes them | **Stopped**: the person sees no number (they are told someone else used it), so there is nothing to type that matches |
| The same, when the person answers first | Stopped (single use) | Stopped | Stopped |
| A messenger account taken over, the number asked in the same chat | Not stopped | Not stopped: the attacker answers in the chat with their own number | **Not stopped**, the same way. Stopped only if the number is asked **by voice** of someone whose voice the admin knows, which is why every sentence says "call" |
| The link changed on the way (a door of the attacker's) | Not stopped: the person joins the attacker's "home", the attacker answers the real invitation | Stopped if compared (one in a million) | Stopped (one in a million) |
| An admin who does not bother | Lets anyone in | Lets anyone in | Cannot: there is no way on without a number |
| A stolen admin phone with the PIN ([section 6](#6-the-new-wording-of-rule-8)) | Not stopped | Not stopped (the thief holds both screens) | **Not stopped**. Limited by the announcements and the list, not by the number |
| Someone standing next to the person, using their phone | Not stopped | Not stopped | Not stopped |

**What a household that knows nothing about any of this will do:**
- With a tap, they tap. It protects nothing the single use does not already protect.
- With numbers to compare, most glance and tap; some never call.
- With a number to type, they cannot go on without asking for it. Some will ask by message rather than call, which still stops a forwarded or leaked invitation; it does not stop a messenger account taken over.

**Decided (the owner, 2026-11-30, as recommended): the number, typed by the admin with the PIN, for everyone invited from away, guests included** ([decision 2](#decisions-taken-by-the-owner-2026-11-30)). Guests skip approval at the panel today because the person adding them is standing in front of the panel. From away nothing stands in for that, and a guest from away can use the home from anywhere until the end time. **The cost:** a call (or a message) before anyone gets in, every time.

## 4. The invitation's own door

### Why not one of the home's own endpoints
The obvious design puts the home's key and a secret in the link, and lets the home's endpoint for away from home (its second endpoint, #36: the home's key, its relays, and IP sockets on any port) admit the newcomer through a relay while the invitation is open. The endpoint on the home network has no relay at all, so it could not be the door either. Read against iroh 1.5, that design gives too much to anyone who holds the link:
- **The home's key would be in every chat history and backup for good.** With it, anyone can tell whether the home is online, and be told by the relay when it goes off ([`away-from-home.md`](away-from-home.md), "What the gate cannot stop yet").
- **A completed handshake hands over the home's addresses.** iroh registers a connection and adds the endpoint's own addresses (for the endpoint for away: its local addresses, and its public address from QUIC address discovery, which it runs with its relays) to it as candidates **before** the `after_handshake` hook runs (`away-from-home.md`, review finding 3; `iroh-1.5.0/src/endpoint/connection.rs`, `conn_from_noq_conn`). Anyone holding the link could complete a handshake, so anyone holding the link would learn where the home is.

### The invitation's endpoint
For each invitation the home makes **a second iroh endpoint**, its door:
- **A fresh random key**, made when the invitation is made and kept in `invitations.json`. Not derived from the link: anyone holding the link could then connect to the relay with the door's own key and take the door's place, since a relay delivers to the newest connection of a key (`iroh-relay`, `Clients::register`), and pretend to be the door to the invited person.
- **Relays only** (`Builder::clear_ip_transports`), with the home's relay list (`RelayMode::Custom`), no address lookup, and the `Minimal` preset like the home's endpoint. With no IP transport, iroh runs no QUIC address discovery and has no direct address at all. So a connection to the door carries **no address candidates**, and the door cannot be asked to probe an address either (it has nothing to send one with). Nobody who reaches it learns where the home is ([Sources](#sources-what-was-verified-and-where)). For the same reason no path through the door ever becomes direct.
- **One protocol:** `vesta/invite/1`.
- **Opened when the invitation is made, and only then.** The home waits for the door to be on a relay (`Endpoint::online`; a person is waiting for the "Send" screen, so a few seconds are fine) and puts that relay first in the link.
- **A relay the household runs with access control** (only listed keys carried, `away-from-home.md`'s remedy for the "home is online" leak) would not carry the door or the newcomer. Invitations are not offered with such a relay until the home can tell it to admit them.

The home's two endpoints, and their gate, **do not change**. The newcomer's key is a stranger at both, ignored like any other, until it is let in ([section 5](#5-what-does-not-change)).

### Its gate, and its hook
Before anything is computed or sent, as on the home's endpoint (`arrival`):
1. **Through a relay, the key of the phone that answered** (once one has): a slot from a pool of 2 kept for it alone, so nobody can crowd it out while it waits.
2. **Through a relay, any other key**: a slot from the door's pool, 4 at once, 1 per key.
3. **Anything else** (a custom transport, iroh's own stand-in addresses; with no IP transport nothing else should arrive): `Incoming::ignore()`.

Then, after the handshake, the hook (`after_handshake`): `vesta/invite/1` only, and the phone is the key TLS proved (`Connection::remote_id`), never the key the relay stamped on its packets (iroh does not compare the two). A connection that has not sent the secret, or that is not the answering phone asking for its status, within 10 s is closed.

**Why letting any relayed key reach a handshake is right here, unlike on the home's endpoint:** only the link's holders and the relays it names know the door's id, the door has no address to hand over and nothing of the home to give before a phone is let in, and nothing is read until the secret is shown. **What it costs:** someone who knows the door's id can take its 4 handshakes with made-up keys, or fill the relay's queue toward the door (512 packets, `iroh-relay`), and keep the invitation from being answered. Both kinds of party can already do as much: a link holder by answering first, the relay by dropping packets. The admins then see "ended without being used" and send a new one another way. Once a phone has answered, its own pool keeps its way in open.

### The exchange (`vesta/invite/1`)
One bidirectional stream per request, a small JSON message each way, after the handshake has completed (the door, like the home, never calls `into_0rtt`).

**From any phone that shows the secret:**
- `Look { secret }` → `Offer { home_tag, home_name, role, guest_until, ends_at }`. Uses nothing up. `home_tag` is `HMAC-SHA256(key = the home's opaque id, "vesta invite home v1" ‖ door id)`: a phone computes it for each home it has, and one that already belongs to this home says "This phone already uses {{home}}" instead of answering. The opaque id itself, which the home gives only to its phones, is not handed to link holders.
- `Claim { secret }`, from the phone's own key for this home, which it has kept in its keystore first, under the door's id, as joining keeps a key before asking (`client::prepare`). On the same stream:
  1. The door refuses a key that is the home's, the door's, one of the home's phones (`clients.json`) or removed in this run: an invitation never changes an existing phone's role. If the invitation has been claimed already, by any key, the same one included, the answer is `Used`.
  2. door → phone: `Committed { c = SHA-256("vesta invite commit v1" ‖ h) }`, where `h` is 16 random bytes.
  3. The phone saves `c` and its own 16 random bytes `p` with the invitation, then sends `Nonce { p }`. **It never sends a value for this invitation again.**
  4. The door saves the claim (the key, `h`, `p`, no wrong numbers yet) in `invitations.json`, then sends `Revealed { h }`, and tells the admins. **It never runs this exchange again for this invitation.**
  5. The phone checks `h` against `c`. Both compute `number = (first 4 bytes of SHA-256("vesta invite number v1" ‖ door id ‖ phone key ‖ h ‖ p), big endian) mod 1 000 000`, shown as two groups of three digits.

  A claim that stops before step 4 uses up nothing at the door (one that has not reached it in 10 s is dropped). A phone that sent `p` and lost the connection before `Revealed` asks `Status`, below. If the door refuses it instead (it closes the connection without an answer, which is how it says "you did not answer this"), says anything but `Revealed`, gives an `h` that does not match `c`, or does not answer before the end, the phone says "This invitation didn't work", and never claims it again. Two claims at once: the first to reach step 4 wins.

  This is the commit-then-reveal comparison of Bluetooth's numeric comparison and ZRTP's short authentication string, on SHA-256. The side that speaks last (the phone) cannot change what the door committed to, and the door cannot pick its value after seeing the phone's. A party in the middle runs two exchanges, one with the person's phone and one with the home's door, and has to make two independently random numbers match: one chance in a million. Retrying is what would make it more: a door that aborted and started again, or a home that ran a second exchange for the same key, would give a fresh draw each time. Steps 3 and 4 are why it gets one.

**From the answering phone's own key only** (the hook checks the TLS key):
- `Status` → `Waiting { h }`, `NotLetIn`, `Ended`, or `LetIn { home: the home's endpoint id, home_id, home_name, role, guest_until, lookup, relays }`. The home holds the stream for up to 25 s while nothing changes, so a phone on the waiting screen hears at once. `Waiting` repeats `h`, for a phone that lost `Revealed`; it is checked against `c` like the first.
- `LetIn` is **the first time this phone learns the home's key.** The phone checks that `home_id` gives the `home_tag` of the `Offer`, and that it has no home with that key or that id. Then it moves its key from the door's id to the home's and saves the entry, as joining does. **An invitation never replaces a home already on the phone**: a door that named another home's key in `LetIn` would otherwise overwrite it. It then dials the home's key through its relays, reaching the home's endpoint for away, whose gate now lets it in ([`away-from-home.md`](away-from-home.md), section 1).
- Once the home has seen this phone's first connection, the invitation is done and its door closes.

**Letting in, on the home's side:** an admin, on the panel or a phone, enters the PIN, checked and counted as the PIN always is, and then the number. A wrong PIN never counts as a wrong number. The number is compared in constant time with the one the home computed. On a match the home adds the claimant's key to its phones with the invitation's role and end, and records which phone (or the panel) invited it. It never touches an existing entry: step 1 refused existing keys, and the check is made again here. After three wrong numbers the claim is refused. Either way the phone is told on its next `Status`.

### Who can do what while an invitation is open
The threat model's rows are extended in [`pairing.md`](pairing.md) ("Threat model": the rows for invitations, and the thief, relay, panel and EndpointId rows); this is the reasoning behind them.
- **Anyone who knows the home's key** (a removed phone, someone who once photographed a code) gains nothing: the home's endpoint is unchanged, and the door has a key of its own that is only in the invitation. They cannot find the door, nor tell that an invitation is open.
- **Anyone who learned the door's id but not the secret** (the relay operator sees the key; a link whose secret was cut off on the way) can tell while the door is up, and can reach a handshake. Nothing more: no address comes with it, and nothing is answered without the secret. They can also keep the invitation from being answered (above).
- **Anyone holding the whole invitation** can:
  - look: the home's name, the role, a guest's end, a tag that only the home's phones can recognise;
  - answer it first, then wait for an admin who will ask the invited person for the number (and find there is none);
  - answer it second, and get "Someone else used this invitation" while the admins are told;
  - keep the invited person out of that invitation by answering first, or by taking the door's handshakes before anyone answers. In the second case nobody is told until it ends unused.

  They cannot be let in without the number on the invited person's phone, nor learn the home's key, an address of the home, its opaque id, its lookup secret or any relay beyond those in the link (`LetIn` goes only to the claimant's own key). They cannot use it twice, after its end, or once cancelled, nor raise the role or the end (the claim carries neither), nor claim with the key of one of the home's phones.
- **The phone that answered, before it is let in,** can ask for its status and see its number. It is a stranger at the home's own endpoint, and can change nothing about the invitation.
- **A malicious relay** can drop or delay the exchange (the invitation then ends unused, and is said so). It can stamp any key on packets before the handshake, which costs at most a handshake that the hook then judges by the key TLS proved. It cannot read or change the exchange (end to end to the door's key) or steer the number (it comes from both sides' values).
- **Someone who changes the link on its way** (a door and relays of their own) can make the person's phone talk to their door, see its public address, and even "let it in" to a home of theirs, as a malicious QR sticker can ([`pairing.md`](pairing.md), threat model). With the real invitation as well, they can answer it at the home. They cannot get their own phone let in at the real home, except by one chance in a million, once. They cannot make the person's phone replace a home it already has, nor give it anything of the real home.

### Replay and 0-RTT
- **The door never reads early data**: like the home's endpoint, it obtains a connection only after the whole handshake, and never calls `into_0rtt`.
- **The phone's side** makes a new endpoint for each invitation, with no TLS session tickets (`Builder::max_tls_tickets(0)`), so nothing it sends can be early data.
- **A replayed first flight** never completes a handshake without the phone's key.
- **A replayed claim** gets `Used`, from any key.

### A relayed path that becomes direct
It cannot. The door has no IP transport, and the phone's endpoint for the invitation has none either (`clear_ip_transports`). Neither has a direct address to offer, so iroh has nothing to punch. This also means the door learns nothing about where the phone is beyond what the relay sees.

The phone's later connections to the home itself are an ordinary phone's: plan B through a relay, and a direct path when hole punching finds one ([`away-from-home.md`](away-from-home.md), section 5).

### What is left when the invitation closes
- **The door's endpoint is closed** (used, refused, ended, cancelled, the switch turned off). The relay drops packets for a key that is not connected (`iroh-relay`, `Clients::send_packet`), and nothing ever answers that id again.
- **The link is dead**: its door's key is never reused.
- **The home keeps** the notices of what happened, and, if the phone was let in, that phone in its list, marked "joined from away, invited from…". `invitations.json` drops the entry.
- **The phone that was not let in** deletes the key it made, as joining does when the home says no.

### The phone's side
- **Nothing goes out before "Open".** Then a new endpoint for the invitation, from the phone's new key for the home: relays only (the link's), no IP transport, no tickets, no address lookup, `FallbackMode::Never` for the relays' names, as for plan B.
- **"Not now" keeps nothing.** The key made at "Open" stays in memory for the look. At "Join" it is kept in the keystore under the door's id, and `homes.json` keeps the invitation (optional fields of version 2, which an older app reads and writes back without): the door's id, its relays, its end, `c` and `p`. **Never the secret**: after the claim it is not needed, and iOS backs up the app's data folder ([`pairing.md`](pairing.md), "iOS: what is still needed").
- **A link never touches a home's key.** Homes' keys and invitations' keys share the keystore's names (both are keys), so `homes.json` also lists the doors whose keys it kept for invitations, the only names an invitation may write or remove. A link whose door is the key of a home already here is refused before anything is kept ([review of step 1](#adversarial-review-of-step-1s-code), finding 1).
- **Answered once from a phone.** A link opened again while its claim waits, or after it was forgotten, is refused before anything is kept or sent: `homes.json` remembers the last 64 doors this phone is done with. Opening the message twice can neither spoil the claim nor send a second value.
- **While it waits**, the phone closes its endpoint when VESTA leaves the screen, and asks again when it comes back.
- **It never dials a home-network address** for an invitation: it has none, and the door has none to give.

## 5. What does not change
- **The code on the panel** stays for people who are there, and is refused from away on every path ([`away-from-home.md`](away-from-home.md), "Pairing stays impossible from outside, on every path"). The pairing hook, the window and its rotation are untouched.
- **The home's two endpoints and their gate**: only the home's current phones get through a relay, to the endpoint for away; the endpoint on the home network never has a relay. Invitations never add anything to either; a phone let in is a phone.
- **Keys never leave a phone.** The new phone makes its key and keeps it in its keystore before it claims, as for the code.
- **The role, and a guest's end, are the invitation's.** The claim carries neither, and the home adds the phone with the invitation's grant. A phone that is already one of the home's does not answer an invitation (`home_tag`), and the home never lets an invitation change an existing phone.
- **A phone never loses a home to an invitation**: `LetIn` for a home it already has is refused.
- **Removing works the same**: from the panel or an admin phone, with the PIN for someone who lives here, at once, wherever the phone is.
- **iOS and Android need no new permission**: no camera, and no Local Network (the phone never dials a home-network address for an invitation; it may later, once it is a phone of the home and is at home).

## 6. The new wording of rule 8
**The sentences**, to replace rule 8's first bullet in `AGENTS.md`. The owner accepted them (decision 1, 2026-11-30). They go into `AGENTS.md` in step 5 of [the plan](#8-the-implementation-plan), the pull request in which invitations become usable by a household, so that the rules and the code agree at every commit; until then rule 8 stays as it is, and so does the code a household can reach.

> - **Joining a home:**
>   - **At home**, a phone scans a QR code shown on the Hub's own screen, containing the Hub's public key and a single-use 128-bit secret that rotates while shown. It is accepted only from the home network, never through a relay. Physical presence is required but not sufficient: adding anyone other than a time-limited guest also needs an admin's approval (the settings PIN, or an admin phone).
>   - **From anywhere**, an admin with the settings PIN invites one person, as a member or a guest for at most 31 days (never an admin), with a link sent through any messenger. The link carries a single-use 128-bit secret that can be answered for at most 24 hours, and opens a door of its own, reachable only through the home's relays. It never carries the Hub's key or an address. The phone that answers gets in only after an admin, with the settings PIN, types the number shown on that phone, asked of the person by voice. Until then it learns only the home's name, the role offered and a guest's end, and the relays named in the link.
>   - Every addition, invitation and refusal is announced to every admin and on the panel, and stays until each has seen it. The settings PIN is changed only at the panel. Spec: `docs/architecture/pairing.md`, `docs/architecture/invitations.md`.

The goal in `pairing.md` ("Being in the home is required, but not enough") becomes "Being in the home, or being invited by an admin and let in by number, is required".

### What is given up, plainly
- **Today a stolen settings PIN is useless without standing in the house.**
  - **The PIN alone** stays useless from away: invitations are made at the panel (in the house) or from an admin's phone.
  - **A member's phone and the PIN:** useless too, since members cannot invite.
  - **An admin's phone, unlocked, and the PIN** (watched over a shoulder, written on the fridge): with invitations, the thief can invite phones of their own from anywhere, as members or guests, and let them in. **Those phones stay after the stolen phone is removed.** That is the real change: a stolen admin phone's access used to end with its removal; now it can be made to outlive it.
- **An admin's stolen unlocked phone without the PIN** can do what it could under [`away-from-home.md`](away-from-home.md): use the home from anywhere until removed, and sensitive commands too (the owner's decision 4) if the thief gets past the phone's biometric prompt. That prompt is biometrics only (the owner's decision, 2026-11-30: no phone code as a fallback). A thief who knows the phone's code can still add a face or finger of their own, until the check is tied to the ones set up when the phone joined (`away-from-home.md`, "What biometrics only does not stop yet"). It cannot invite or let anyone in.

**What limits it, all of it buildable now:**
- **The PIN for every invitation and every letting-in**, on the panel and on a phone ([decision 4](#decisions-taken-by-the-owner-2026-11-30)), checked and counted at the home: 5 tries, then a lock that doubles, saved before each guess ([`pairing.md`](pairing.md), "The settings PIN").
- **The PIN is changed only at the panel.** Otherwise the thief could change it from away, and the household could no longer remove the phones the thief let in, nor the stolen phone. On the wall tablet there is no way to reset it short of setting the home up again. Today any admin phone can change it (`PUT /api/v1/settings-pin`); pull request 2 refuses it from a phone.
- **No admin by invitation** ([decision 3](#decisions-taken-by-the-owner-2026-11-30)): a thief cannot make a second admin to invite more after the first is removed.
- **A guest by invitation lasts at most 31 days**, whatever the PIN.
- **Announced where the household is**: on the panel's main screen and on every other admin phone, each with its own "seen", so clearing them on the stolen phone hides nothing.
- **The list of phones says who invited whom** ("Joined from away · invited from Alex's phone"). Removing a phone offers to remove the phones it invited, and cancels its open invitations.
- **At most 4 open invitations**, each answerable for 24 hours.
- **Not done, and why:** a rule that a second admin must let in what the first invited would stop a lone thief, but many homes have one admin. It is an option ([decision 4](#decisions-taken-by-the-owner-2026-11-30)), off by default.

## 7. Alternatives, and why not
| | What it is | What it gives up | Why not |
|---|---|---|---|
| **Only when both phones are at home** (today's sketch in `pairing.md`) | An admin's phone at home shows or sends an invitation; it is accepted only on the home network | Nothing of today's rules | It does not answer the question: the person is not there. It only helps devices without a camera, which can already be added from a debug build's terminal |
| **Guests from away, members only at home** | As designed, but only "A guest" can be chosen when inviting | A family member abroad stays a guest (at most 31 days at a time) until they come home and scan the code | A real option, and the narrower one: a stolen admin phone with the PIN can then only make phones that end by themselves within 31 days. **Offered to the owner, who chose the wider design** ([decision 1](#decisions-taken-by-the-owner-2026-11-30)) |
| **An invitation that works once the person arrives** | Sent from away; accepted only on the home network (the person must come to the house's Wi-Fi), with no number to compare | Nothing of today's rules: presence stays required | It lets the admin be away, not the person, and the person in the owner's question is not at home. It would replace the "without a camera" sketch well. **Offered to the owner** as the narrowest choice, **not chosen** ([decision 1](#decisions-taken-by-the-owner-2026-11-30)) |
| **The home's own endpoint as the door** | The link carries the home's key; the home's gate lets the newcomer through while the invitation is open | — | Every invitation would leave the home's key in chat histories for good, and anyone holding it would get the home's addresses from the handshake ([section 4](#why-not-one-of-the-homes-own-endpoints)) |
| **The door's key derived from the link** | Nothing to store on the home | — | Anyone holding the link could take the door's place at the relay (a relay delivers to the newest connection of a key) and pretend to be the home to the person |
| **A key derived from the secret that every holder knocks with** (this design's first draft) | The door's gate could ignore every key but one before the handshake | — | Every holder shares that key at the relay, which delivers only to the newest connection of a key, while iroh's client merely logs that it was displaced and does not reconnect: anyone holding the link could keep the person out, silently, for the invitation's whole life. And the claim's key would not be proven by TLS ([review](#adversarial-review), findings 4 and 5) |
| **A tap, or numbers compared by eye** | Less to do for the admin | — | [Section 3](#three-ways-to-approve-and-what-each-stops): they stop nothing the single use does not, unless the household compares, and most will not |
| **The number from TLS's keying material** (`export_keying_material`) instead of a commitment | One round less | — | Whoever answers a handshake picks its random values after seeing the other's, so someone in the middle can try values until six digits match. The commitment exists to stop that |
| **A short code the person types instead of a link** | No messenger needed | — | A code a person can type is short enough to guess, so it would need a counter and a lock, which lets anyone block invitations. It would still need the relays and the door's id, which do not fit in a typed code |

## 8. The implementation plan
Each is one pull request with its tests. **CI runs every test on loopback with iroh's relay for tests**, as the gate's tests do (`host/gate_tests.rs`: `run_relay_server`, a self-signed certificate, the endpoints given that relay explicitly), with no internet and nothing sent to n0.

**What it needs first** ([correction](#corrections-after-the-homes-endpoint-for-away-was-built) 4): [`away-from-home.md`](away-from-home.md)'s pull request 2, which gave the home **a second endpoint** for away, with the home's key and its relays (#36: `host/away_endpoint.rs`, `LinkOptions::away`, the relay list in `PairResponse` and in `LinkInfo`; the endpoint on the home network has no relay), and its pull request 3, the phone's plan B, for the new phone's first connection to the home (#40). Both are merged.

1. **The invitation in `vesta-link`** (library; nothing uses it yet).
   - **Contents:** the version 2 payload, and `from_link` reading the version before the length; `invitations.json`; the door (relay-only endpoint, its gate, its two pools, its hook, `vesta/invite/1` with the commitment and the number); on the phone's side `client::invitation` (look, claim, status, `LetIn` saved as a join that never replaces a home); `LinkHost` gains make, list, cancel, let in, refuse and the invitation's events; `clients.json` records which phone, or the panel, invited a phone (an optional field, so an older hub keeps reading it).
   - **Not `PhoneLink` and `LinkEvent` yet:** `vesta-hub` implements `PhoneLink` twice (`memory_link.rs` and its tests) and matches every `LinkEvent`, so changing them is pull request 2's, in the hub. In this one the calls and the events are `LinkHost`'s own, and nothing in the hub or the apps calls them.
   - **Tests:**
     - The link: a round trip; every truncation; an unknown version; 0 or 7 relays; a relay that is not `host[:port]`; a relay inside a network, as an address or a name, on loopback too outside the crate's unit tests; n0's four relays fit in 201 bytes and a longer list is cut, the door's relay kept; an app reading only version 1 says it needs an update; `Debug` and the logs (captured at every level) never hold the secret.
     - A phone with nothing but the invitation, relay-only, joins after the number is typed, then reaches the home's own endpoint through the relay and opens an API stream.
     - Not let in: refused; three wrong numbers; the invitation ending while it waits; cancelled while it waits (the door goes silent).
     - Single use: a second phone gets `Used`, before and after the first is let in, and the event is raised once; the first phone claiming again gets `Used` too; a `Status` from it after a lost `Revealed` gives the same `h`.
     - The number: both sides compute the same digits; a door that reveals a value other than the one it committed to, says the invitation is open after `p` was sent, or breaks off and starts again, ends the invitation on the phone, which never sends a second `p`.
     - Someone in the middle: a test door between the phone and the home, holding the real invitation, never gets its own phone let in with the number the person's phone shows (a fixed seed in the test, not one in a million).
     - Keys: a claim from one of the home's phones' keys, a removed key, the home's or the door's key is refused; an existing phone's role never changes.
     - `LetIn`: only to the claimant's key (any other key asking for `Status` gets nothing); a `LetIn` naming a home already on the phone, or whose id does not give the `Offer`'s tag, is refused and nothing on the phone changes.
     - The door's gate and hook: 100 made-up keys take at most the door's pool, never the claimant's, and get nothing without the secret; a relay double that stamps a key other than the one its handshake proves gets nothing for it.
     - No addresses: the phone's connection to the door has only a relay path, and the door's endpoint reports no direct address and no QUIC address discovery.
     - The home's own endpoint: the claimant's key before it is let in is ignored through the relay; after it, it gets in.
     - The role and end: a claim cannot change them; an admin invitation is refused; a guest invitation over 31 days is refused; a guest invitation is refused on a home set to keep guests at home (`GuestReach::AtHome`, unsurfaced); a guest invitation whose end passes ends the invitation.
     - Time: the clock set back neither keeps an invitation open nor brings one back.
     - A restart: an open invitation, and a waiting claim, survive it on the same folder, with the same number; a damaged `invitations.json` drops them and raises an event.
     - 0-RTT: the phone's invitation endpoints keep no tickets; the source check for `into_0rtt` covers the door.
     - Removing the phone that made an invitation cancels it.
   - **Needed the owner's** decisions 1, 2, 3 and 5: taken.
   - **As built** (the pull request of this step). Where it differs from, or adds to, the text above:
     - **The calls are `LinkHost`'s**: `invite`, `invitations`, `cancel_invitation`, `let_in` (the typed number, as text: six digits with any spaces; anything else is not a number and never counts as a wrong one), `refuse_invitation`, `subscribe_invitations`, and `invited_by` / `invited` for "invited from" and "Remove them too?". The PIN is the hub's to check before `invite` and `let_in` (step 2).
     - **The events** (`InvitationEvent`): answered; tried again (once per invitation, however often, so a link holder cannot flood the admins); let in; not let in (by an admin, or by the third wrong number); ended (unanswered, or answered and not let in in time); cancelled (by an admin, the inviting phone removed, away switched off); lost (`invitations.json` unreadable at start). Events raised before anyone subscribed, at start, go to the first subscriber. Letting in also raises `LinkEvent::PhoneAdded`, as any addition does.
     - **The phone that answered stays welcome at its door** after it is let in, when it has become one of the home's phones (which the door otherwise refuses), until it has collected `LetIn`; not if it was removed in the meantime, and `LetIn` goes out only while it is still a phone of the home.
     - **A door that told its phone "not let in"** closes once the phone has read the whole answer; one that let its phone in, once the home sees that phone's first connection; any other at its end. A cancelled or ended door goes silent at once.
     - **Times**: a connection's first request within 10 s, and a look or a claim done within the same 10 s; a status request held up to 25 s while nothing changes; at most 2 status connections open per door. Anything the door will not answer is closed with one code (`BAD_REQUEST`), whatever the reason.
     - **If a phone is added another way** between its claim and the number (the code on the panel, say), typing the right number lets nobody in: the invitation is not let in, and the phone already on the home is untouched.
     - **The phone keeps** the claim in `homes.json` (`invitations`, an optional field of version 2) and its key in the keystore under the door's key, from "Join" until it is let in; `homes.json` also lists those doors (`invitation_keys`, the only keystore names an invitation may write or remove) and the last 64 it is done with (`spent_invitations`); `Homes::add_invited` moves the key and never replaces a home (same key or same opaque id).
     - **Saving**: the latest time seen reaches `invitations.json` at most once a minute while invitations are open; a cancel or refusal that cannot be saved holds at once and the caller is told (`Storage`); after a crash between the two saves of letting in, a claimant already listed as invited counts as let in.
     - **Checked again under the lock** just before a new invitation is kept: the home still reachable from away, the inviting phone still listed.
     - **Test seam**: in this crate's unit tests only, the exchange's values can be fixed (`invite::fixed`), so the test of someone in the middle is decided by its inputs.
     - **Fixed while testing**: a door whose invitation was cancelled before its task first ran never noticed; each door now looks at its invitation when it starts.
     - **Counted** (corrected while building step 3's screens): only invitations still **waiting** (nothing decided, time not over) count toward the 4 (`Book::waiting`); one let in or not let in used to keep its place until its end, so "Cancel one first" could show with nothing to cancel. A decided one keeps its door until its phone has read the answer (or for a day), so the invitations kept are bounded on their own: at most 8, decided ones included (`MAX_KEPT_INVITATIONS`, `Book::has_room`), so making, answering and refusing over and over cannot keep doors running. The simulated link (`memory_link.rs`) counts the same way.

2. **The home's API and notices in `vesta-hub`.**
   - **Contents:** `POST /api/v1/invitations` (admins; the PIN; the role, a guest's end, the name), `GET /api/v1/invitations`, `DELETE /api/v1/invitations/{id}` (admins, no PIN), `POST /api/v1/invitations/{id}/let-in` (admins; the PIN, then the number; on the panel too), `POST /api/v1/invitations/{id}/refuse`; the link itself only in the answer to the admin who made it, never in a list, a log or a WebSocket message; `notices.json` with a "seen" per viewer; `pairing_alert` kinds for invitations; "invited from" in the list of phones; `PUT /api/v1/settings-pin` refused from a phone.
   - **Tests:** `tests/phones.rs` and `tests/phone_api.rs` style: every role against every route; the PIN counted on the wrong-PIN path, and a wrong PIN never counted as a wrong number; three wrong numbers; notices seen by one viewer still unseen by others; the link absent from every answer but the first and from the logs; changing the PIN from a phone refused; end to end with `vesta-hubd --dev` and the web's e2e (the panel's flow, with the claim made by the `vesta-link` example from the test).
   - **Needed the owner's** decisions 4 and 6: taken.
   - **As built** (the pull request of this step):
     - **Off until step 5.** `HubOptions::invitations` is `false` for every hub with a real link: each `/api/v1/invitations` route answers `404 invitations_off`, whoever asks, so a direct API call can make no invitation, even with an admin's session and the PIN. With it on (the tests, and `vesta-hubd --dev`'s simulated phones, which no household is behind), they take an admin's session and the PIN. Rule 8 still says pairing is at home only, and stays true at every commit.
     - **The seam:** `PhoneLink` gains `invite`, `invitations`, `cancel_invitation`, `let_in`, `refuse_invitation` and `invited` (defaults: none, so other links compile unchanged); letting in, refusing and cancelling say who does it (the panel or an admin's phone). `LinkEvent::Invitation` sits next to #44's `LinkEvent::UsedAway`, and carries who did it (made, let in, refused, cancelled). The link keeps what happened before anyone listened (an unreadable file at start, invitations cancelled at start, a first use from away) for its first receiver, the Hub's notices, which subscribe before any session; it buffers 1024 events for each receiver. A phone let in is announced by the invitation's own event and a plain "the list changed", never `PhoneAdded`: the panel reads that as the phone that scanned the code on its screen.
     - **The routes** (`vesta-hub/src/invitations.rs`, admins only): `GET`, `POST /api/v1/invitations`, `DELETE /api/v1/invitations/{id}`, `POST …/{id}/let-in` and `…/{id}/refuse`. The PIN always to invite and to let in, before the number; everything that can be refused without it is refused first, so none of it costs a guess; three wrong numbers end the claim (counted by the link); no PIN to cancel or refuse. The link is in the `201` to whoever made it and nowhere else.
     - **The PIN changed only at the panel:** `PUT /api/v1/settings-pin` from any phone is `403 pin_panel_only`, before anything is read or counted. This takes away what admin phones could do until now (the owner's decision 4).
     - **Notices** (`vesta-hub/src/notices.rs`, `notices.json` in the home's folder, `0600`): every `invitation_*` kind (made, answered, tried again, let in, not let in, ended, cancelled, all lost) and #44's first use from away (`used_away`), which fits the same place, each with who did it when someone did. A "seen" mark per viewer, the viewer being whoever asks (the panel, or the admin phone by its id), never something a request says; nothing removes a notice. 30 days; at most 500, and past that only the kinds anyone with the PIN can repeat go (made, answered, tried again, not let in, ended, cancelled): who was let in, a first use from away, invitations lost and notices missed are never pushed out, and while the panel has not seen them a clock jumping ahead cannot wipe them either. The task that hears the link only records in memory; another writes the file, one write at a time with the latest list; if the Hub ever falls behind the link it keeps a `notices_missed` notice. A file that cannot be read is set aside (damaged) or left alone (unreadable), never overwritten. `GET /api/v1/notices`, `POST /api/v1/notices/seen`, no PIN. Admins hear each one live as a `pairing_alert`, with the invitation's id and name (the alert kinds of `PairingAlertKind`); the panel drops those until its screens exist (step 3).
     - **"Invited from"** is `Phone.invited_by` in the list of phones, and `Phone.let_in_by` says who typed the number. **"Remove them too?"** (`RemovePhone.invited_too`) removes the phone and every phone it invited **or let in**; after the phone is gone it looks again (its invitations end with it, so nobody new can join through it), and it goes on past a save that failed, saying so at the end.
     - **A consequence of the PIN only at the panel, for the owner's eye:** on a headless hub the wall panel is an iPad, which is a phone to the hub, so the PIN can then be changed only from a browser on the hub's own machine (signed in with a login code). Nothing else is affected.
     - **Development:** `MemoryLink` (`--dev`, the hub's tests) has invitations that behave like the real link's as the Hub sees them, and `POST /api/v1/dev/invitations/{id}/answer` plays the invited phone and says its number, for building step 3's screens.

3. **The panel's and admin phone's screens** (`web/src/phones`): "Invite someone who isn't here", the share sheet and "Copy", the invitations in the list, the PIN and the number pad, the notices banner on the panel's main screen, "Remove them too?".
   - **Tests:** web unit tests of the store and the flow; e2e against `vesta-hubd --dev`.
   - **The share sheet** on the phones comes from the phone plugin (Android `ACTION_SEND`; iOS once the plugin has an iOS side, [`pairing.md`](pairing.md), "Moving iOS behind the same commands"); "Copy" works everywhere.
   - **Needed the owner's** decision 6: taken.

4. **The invited phone** (`apps/tauri`, `web/src/phone`): a version 2 link from the system or from "I have an invitation"; "Open", look, join, waiting with the number, every ending, the invitation kept in `homes.json` without its secret; then the home as usual.
   - **Tests:** `phone/tests.rs` against a real home and the test relay (joined after the number; every ending; nothing sent before "Open"; nothing logged, at every level); web unit tests; the Android emulator with the link sent as an intent (as for the code), against a home on this machine whose door uses the test relay.
   - **Before invitations ship:** the pairing domain (`pair.usevesta.org`, the project's since 2026-12-01) serves the page with the policy as a header, the page's text and its verification files: Android's `/.well-known/assetlinks.json` (the app's id and its release signing certificate's fingerprint) and Apple's `/.well-known/apple-app-site-association` (the app's id), with the app's Associated Domains entitlement on iOS; exactly what each holds is in [`pairing.md`](pairing.md), "Opening the app from the phone's own camera". None exists yet (no release signing key exists either), and until the page exists the name must not resolve at all (no parking page, no wildcard record: [`pairing.md`](pairing.md), "QR payload"). Until they do, an invitation opened from a message opens the browser (or, on Android, a chooser), never VESTA by itself, and **"I have an invitation" (pasting the link) is the way in**.
   - **Needed** the owner's decision 6 (taken) and [`away-from-home.md`](away-from-home.md)'s pull request 3 (merged, #40).
   - **As built, the phone's side without its screens** (the screens wait for the interface's redesign). Invitations stay off in every hub, so nothing a household can reach changes.
     - **Where an invitation comes in.**
       - **From the system**: Android's intent, through the phone plugin as for the code (the same `https://pair.usevesta.org/p#…` links, told apart by their version; a link on any other host is not VESTA's and never arrives, [`pairing.md`](pairing.md), "QR payload"), or a development build's terminal (desktop) or file (iOS simulator). All go through `Phone::receive`: an invitation arrives, a code joins as before.
       - **Pasted**: `phone_invitation_paste`, for "I have an invitation". It answers `arrived`, `not_vesta`, `damaged` (an invitation by its version that does not read, `payload::is_invitation`), `outdated` or `code`.
       - **iOS**: no universal link yet (it needs the domain's verification file and an entitlement), so pasting is the way in there.
       - `phone_join` (the page's scanner) is unchanged: its outcomes and their words are the screens' to extend.
     - **Nothing goes out before "Open".** An invitation that arrives is only read, and waits in memory with its secret. These are refused before anything is sent:
       - a link already here;
       - a link this phone answered or is done with (`Homes::opened_before`);
       - a link whose door is a home's key;
       - a link already over.
     - **The commands**, each also shown in the phone's view (`PhoneState.invitations`, absent when there are none: `{ id, step }`). The steps are `arrived`, `looking`, `offer`, `joining`, `waiting`, `let_in`, `not_let_in`, `used`, `broken`, `ended`, `unreachable`, `already_here`, `spent` and `not_kept` (`phone/state.rs`).
       - `phone_invitation_open` ("Open", and "Try again" after the home could not be reached): makes this phone's key in memory (`client::invitation::new_key`) and looks. A home already here answers `already_here`.
       - `phone_invitation_join` ("Join"):
         1. keeps the key in the keystore under the door's id;
         2. answers, with the claim kept in `homes.json` before this phone's value leaves;
         3. drops the secret from memory.

         A join that did not reach the door keeps the key for another try with the same key.
       - `phone_invitation_dismiss` ("Not now", or OK on an ending). It never dismisses an answer that is waiting or under way. A key kept at a "Join" that never reached the door is let go (`Homes::drop_unanswered`, never once a claim is kept), so the same link can be answered later. One a run left behind (the app closed or killed after such a "Join") is let go at the next start (`Homes::drop_all_unanswered`).
       - "Open" checks again what changed since the link arrived (a home with that key, the link answered meanwhile) before anything is sent. At most 8 invitations are held unanswered in memory; a flood of links drops the oldest never opened.
     - **Waiting.** While VESTA is on screen (the page asked for the view in the last minute), the phone asks each waiting answer's door where it stands, one question at a time, each held by the door up to 25 s, at least 2 s apart. After a door does not answer, or a let-in this phone cannot keep yet, it waits 3 s, doubling up to 30 s.
       - It shows the number as read out ("481 273").
       - Let in: the home is kept with `Homes::add_invited` (never replacing a home here) and shown as `let_in`. The page then offers "Show {{home}}" with `phone_show`.
       - Every other ending forgets the invitation and its key.
     - **Never logged**: the link, its secret, the number or the exchange's values. Only what kind of thing happened.
     - **Test seam** (`vesta-link` feature `test-relays`, `testing.rs`; a release build with it does not compile). The app's tests use iroh's relay for tests, on loopback. From the moment a test asks for it, in that process only, every endpoint of the link uses it and loopback relays are accepted; every dial to a door is counted where it starts (`testing::dials_to`). `invitation_link.rs` still pins the rule for every other build, the feature compiled in or not.
     - **Tests** (`phone/invite_tests.rs`), against a real `LinkHost` whose doors and endpoint for away use that relay:
       - joined after the number (a wrong one first), then the home as usual through its relay;
       - nothing reached before "Open" (counted at the door's dial, and where the phone reaches out);
       - a "Join" that never reached the door: tried again with the same key, let go by "Not now", and let go at the next start;
       - two "Open" at once: one goes ahead;
       - a let-in this phone cannot keep yet is asked again later, never in a loop;
       - the secret never in `homes.json`, which forgets the answer once let in;
       - the link, the secret and the number in no log line at any level;
       - refused, three wrong numbers, ended by the home's clock, and used by another phone first;
       - a damaged link, a newer one, something else, and a code;
       - "Not now" letting the key go;
       - a phone that already uses the home;
       - a link done with.

       The bridge the screens will use is `web/src/platform/invitations.ts`, with its test.
     - **On the Android emulator** (the phone's debug APK; the link sent as an intent with `am start -a VIEW -d`):
       - the invitation arrived and nothing was looked at or sent;
       - the same link again added nothing;
       - a damaged one said so;
       - a code still went to the join;
       - Android's own log shows the link only as `https://<pairing domain>/...` (checked again with `pair.usevesta.org` on 2026-12-01);
       - the app's page, read over the WebView's debugging socket, saw the invitation in `phone_state` and "Not now" removed it.

       "Open" was not tried there: the made-up link's relay is not one to contact. Joining end to end is in the tests above.
     - **Its screens**, and what both steps' screens still leave, are in [The screens still to build](#the-screens-still-to-build).

5. **`AGENTS.md` and the docs**, in the pull request that makes invitations usable by a household (decision 1 accepted them): rule 8 as in [section 6](#6-the-new-wording-of-rule-8), `pairing.md`'s goal and threat model rows as built. Not before, so that the rules and the code agree at every commit.

6. **The real test, by the owner**: an admin's phone on mobile data invites a second phone, also on mobile data, through a real messenger. The run writes down: the second tap after installing; the number read over a call; the seconds from "Join" to the home's screens; the panel's banner; a second phone answering the same invitation; the invitation cancelled and the person's phone saying it cannot reach the home; a stolen-phone drill (the invited phone removed, the inviting phone removed, "Remove them too?").

## The screens still to build
The screens of steps 3 and 4 wait for the interface's redesign. Step 3's (the panel's and admins' phones') are built in pull request #56, which waits as a draft to take the new look. Step 4's (the invited phone's) are not built. The phone's side under them is in place ([step 4 as built](#8-the-implementation-plan)). This section is what building them needs, so that it is a short job on the new design.

### The invited phone (step 4)
Every screen reads its invitation from the phone's view, `PhoneState.invitations`. Each entry is `{ id, step }`, newest last, and the field is absent when there are none. The screens call `web/src/platform/invitations.ts` (`shellInvitations(invoke)`: `paste`, `open`, `join`, `dismiss`), and `phone_show` (`web/src/platform/phone.ts`) for "Show {{name}}". The sentences are section 1's, except those marked **(proposed)**: new words for steps section 1 does not cover, waiting for the owner.

| Where / step | What it shows (en) | (es) | Calls |
|---|---|---|---|
| First screen and "Add another home": the way in | Button "I have an invitation" | "Tengo una invitación" | opens the paste screen |
| Paste screen | Field to paste into, button "Open" ((proposed) label "Paste the invitation here" / "Pega aquí la invitación") | | `paste(text)`; keep nothing |
| paste → `arrived` | go to that invitation | | |
| paste → `not_vesta` | (proposed) "This is not a VESTA invitation" | (proposed) "Esto no es una invitación de VESTA" | |
| paste → `damaged` | "This invitation is damaged. Ask for it to be sent again." | "Esta invitación está dañada. Pide que te la vuelvan a enviar." | |
| paste → `outdated` | "Something needs an update" (as today) | como hoy | |
| paste → `code` | (a wall panel's code) | | `phone.join(text)`, as the scanner |
| `arrived` | "You have an invitation to use a home with VESTA. Open it?" "Open" / "Not now" | "Tienes una invitación para usar una casa con VESTA. ¿Abrirla?" "Abrir" / "Ahora no" | `open(id)` / `dismiss(id)` |
| `looking`, `joining` | "One moment…" | "Un momento…" | |
| `offer {home, role, guest_until?}` | "Join {{home}}?"; "You're invited as someone who lives there." or "You're invited as a guest, until {{when}}." "Join" / "Not now" | "¿Unirte a {{home}}?"; "Te invitan como alguien de casa." o "Te invitan como invitado, hasta {{when}}." "Unirme" / "Ahora no" | `join(id)` / `dismiss(id)` |
| `waiting {home, number?, unreachable}` | "Waiting to be let in". "Call the person who invited you and read them this number:" **number** (as given, "481 273"). "You can close VESTA. It checks again when you open it." Without `number`: "One moment…" in its place. With `unreachable`: also "Can't reach the home that invited you right now". "This phone keeps trying…" | "Esperando a que te dejen entrar". "Llama a quien te invitó y léele este número:" … "Puedes cerrar VESTA. Lo vuelve a comprobar al abrirlo." | none: the shell asks while VESTA is on screen; no "Not now" here (refused) |
| `let_in {home, name}` | "{{name}} is ready", then "Show {{name}}" (as today) | "{{name}} ya está en este móvil", "Ver {{name}}" | `phone_show(home)`, then `dismiss(id)` |
| `not_let_in {home}` | "{{home}} didn't let this phone in". "Ask the person who invited you to send a new invitation." OK | "{{home}} no ha dejado entrar a este móvil". "Pide a quien te invitó que te envíe otra invitación." | `dismiss(id)` |
| `used` | "Someone else used this invitation". "Tell the person who invited you. They can send you a new one." | "Otra persona ha usado esta invitación". "Díselo a quien te invitó. Puede enviarte otra." | `dismiss(id)` |
| `broken` | "This invitation didn't work". "Ask the person who invited you for a new one." | "Esta invitación no ha funcionado". "Pide a quien te invitó que te envíe otra." | `dismiss(id)` |
| `ended {until}` | "This invitation has ended". "It worked until {{when}}. Ask for a new one." | "Esta invitación ha terminado". "Servía hasta {{when}}. Pide otra." | `dismiss(id)` |
| `unreachable` (before or after "Join") | "Can't reach the home that invited you right now". "This phone keeps trying. The invitation may have been cancelled, or that home may have no internet right now." Buttons (proposed) "Try again" / "Not now" | "Ahora mismo no se puede conectar con la casa que te invitó". "Este móvil lo sigue intentando. Puede que hayan cancelado la invitación o que esa casa no tenga internet ahora." (proposed) "Reintentar" / "Ahora no" | `open(id)` (one "Try again" for both) / `dismiss(id)` |
| `already_here {home}` | "This phone already uses {{home}}". "This invitation is for someone else. If you made it, send it to them." | "Este móvil ya usa {{home}}". "Esta invitación es para otra persona. Si la has hecho tú, envíasela." | `dismiss(id)` |
| `spent` | (proposed) "This phone has already opened this invitation". "Ask for a new one if you still need it." | (proposed) "Este móvil ya abrió esta invitación". "Pide otra si aún la necesitas." | `dismiss(id)` |
| `not_kept` | (proposed) "This phone couldn't keep the invitation". "Try again" / "Not now" | (proposed) "Este móvil no ha podido guardar la invitación". "Reintentar" / "Ahora no" | `join(id)` / `dismiss(id)` |

- `{{home}}` can be empty when the home sent no usable name. The page then uses its own word, as for homes today.
- `{{when}}` comes from the shell in RFC 3339 and is shown in the person's language.
- With several invitations, show first the newest that is not `waiting`, and the waiting ones as a list.
- "Not now" on a `waiting` invitation is refused by the shell: nobody stops waiting from the phone.

### What both steps' screens still leave
- **Step 3: Android's share sheet.** Android's WebView has no `navigator.share`, so the Android app offers "Copy" only. The fix is `ACTION_SEND` through the phone plugin: a plugin command, plus the line in `web/src/lib/share.ts` (in #56) that uses it where there is no `navigator.share`.
- **An invitation scanned with the camera.** Today `phone_join` says "Something needs an update": `client::prepare` reads a version 2 link as one from a newer app. The screens give `JoinOutcome` a case for it, with its words, and hand the link to the invitation, as `Phone::receive` already does for links from the system. Until then, pasting covers it.
- **iOS universal links.** An invitation opened from a message reaches the app on iOS only once the pairing domain serves Apple's association file and the app has the Associated Domains entitlement ([`pairing.md`](pairing.md), "Opening the app from the phone's own camera"). Until then it opens in the browser, and "I have an invitation" is the way in on iOS.
- **The proposed sentences** above, and the sentences step 3 added (listed in #56's notes for step 3 as built), need the owner's eye before they ship.

## Decisions taken by the owner (2026-11-30)
The owner read the six decisions below and answered: **all as recommended.** They are recorded here with their costs left as they were put to him, in the order they blocked the work.

1. **Invitations from away at all, and how wide.** **Decided: members and guests, invited and let in from anywhere.**
   - **Cost, as accepted:** rule 8 changes ([section 6](#6-the-new-wording-of-rule-8)). A stolen unlocked admin phone **with the PIN** can make phones that outlive its removal, limited by the announcements, the list, no admins by invitation, and the PIN changed only at the panel.
   - **Not chosen, narrower, guests only from away:** members still join only at home with the code. Anything made from a stolen admin phone ends by itself within 31 days. A relative abroad is a guest until they come home.
   - **Not chosen, narrowest, an invitation that works once the person arrives:** the admin can be away, the person must come to the house's Wi-Fi. Rule 8's presence stays. It does not answer "someone who is not at home".
2. **How a phone is let in.** **Decided: the number on the person's phone, typed by an admin with the settings PIN, for members and guests alike.**
   - **Cost, as accepted:** a call (or a message) every time. Without a call, a messenger account taken over is not stopped.
   - **Not chosen, a tap:** easier, and the invitation becomes a bearer token: whoever opens it first is in. **Not chosen, compared by eye:** as strong only when the household compares.
3. **Admins by invitation.** **Decided: never.** An admin is added with the code on the panel; there is no way yet to raise a phone's role.
   - **Cost, as accepted:** an admin who lives abroad cannot be one until they come once. A thief cannot make a second admin from a stolen phone.
4. **The PIN, and a second admin.** **Decided: the settings PIN for making an invitation and for letting a phone in, on the panel and on a phone; the PIN changed only at the panel; a second admin's approval as an option, off by default.**
   - **Cost, as accepted:** an admin who forgot the PIN cannot invite from away. An admin away cannot change the PIN. Today admin phones are asked for the PIN for adding someone who lives here anyway ([`pairing.md`](pairing.md), "Known gaps").
   - **Not chosen, the key alone:** an admin's stolen unlocked phone could invite without anything else.
5. **How long, and how many.** **Decided: 24 hours to be answered, then 24 hours for an admin to let in; at most 4 open.**
   - **Cost, as accepted:** a person who opens it two days later needs a new one. Longer means longer in chat histories unspent.
6. **The words.** **Decided: the sentences in [section 1](#1-the-story-for-the-two-people), as drafted.**
   - **Cost, as accepted:** "call {{name}}" asks a household for a step it may find odd; it is the step that makes the number mean something.

Two more decisions of the owner's from the same day touch this design, both recorded in [`away-from-home.md`](away-from-home.md):
- **Guests can use the home from away** (its decision 3). "A guest" is offered when inviting; the refusal of guest invitations stays in the code for a home set to keep guests at home, which nothing offers ([section 1](#the-admin)).
- **Sensitive commands need the phone's biometric prompt, biometrics only**, with no phone code as a fallback. What a stolen admin phone can do is stated with it ([section 6](#what-is-given-up-plainly)).

Not asked, decided in this design (the owner may overturn any of them):
- the door is an endpoint of its own, relay-only, with a random key ([section 4](#4-the-invitations-own-door));
- the link never carries the home's key, its addresses, its opaque id or its name;
- the phone knocks with its own key, and nothing goes out before "Open";
- an invitation never replaces a home on the phone, nor changes a phone on the home;
- a guest by invitation lasts at most 31 days whatever the PIN;
- invitations need "Use it away from home" on, and switching it off cancels them; they are not offered with a household relay that carries only listed keys;
- they survive a restart (`invitations.json`);
- cancelling, refusing and "Seen" need no PIN;
- the share sheet's message names neither the home nor the person;
- the pairing domain is the project's (`pair.usevesta.org`), the app reads links on no other host, and the domain must serve its page and verification files before invitations ship.

## Adversarial review
Before hand-in, a reviewer was given only this document, `AGENTS.md`, `pairing.md`, `away-from-home.md`, the code and iroh's sources, and told to get into a home it was not invited to, or to take an invitation meant for someone else. It checked every claim about iroh against the 1.5.0 sources.
- **What it found holds:**
  - a relay-only endpoint has no direct address and runs no QUIC address discovery, and a connection's candidates are only those addresses, so the door offers none (from the code; the first pull request's tests pin it);
  - the home's candidates are attached before `after_handshake`, so the home's own endpoint must not be the door;
  - a relay URL outside the endpoint's map can be dialled;
  - the client's key is mandatory on every handshake;
  - a relay delivers to the newest connection of a key, so the door's key must be random;
  - the home's gate ignores the newcomer before it is let in;
  - with the door's id in the number, relaying the values between two doors gains nothing.
- **What it found wrong:** three real breaks and several weaknesses in the first draft. The design changed for each. Every finding was checked against the code and the sources before it was answered.

| # | Finding | Answer |
|---|---|---|
| 1 | **The number could be ground.** A door of the attacker's (the link changed on the way) could break off before revealing until the number matched, since the phone "keeps trying"; or the attacker could re-claim the real door with the same key ("idempotent") until the home's number matched the one the person reads | **Confirmed; the design changed.** The phone saves `c` and `p` before sending `p` and never sends a second value; anything but a matching `h` ends the invitation on the phone. The door saves the claim before revealing, and never runs the exchange again for an invitation, the same key included. A phone that lost `Revealed` gets `h` back through `Status`, checked against `c`. One draw per invitation, so one in a million holds ([section 4](#the-exchange-vestainvite1)) |
| 2 | **Letting in at the panel needed no PIN** (section 1 asked for it only on a phone), so anyone in the room who had seen the message could answer it and type their own number | **Confirmed; the design changed.** The PIN for every letting-in, on the panel too, checked before the number; a wrong PIN never counts as a wrong number |
| 3 | **A door of the attacker's could overwrite a home already on the phone**: `LetIn` naming another home's key (known to anyone who once photographed a code), with a made-up id that passes the "already uses" check | **Confirmed in the code** (`homes.rs` `add` replaces an entry with the same key). `LetIn` is refused for a home key or id already on the phone, and must match the `Offer`'s tag. An invitation never replaces a home |
| 4 | **The claim's key was never proven** (it rode on a connection made with the shared invitation key), and `PhoneStore::add` overwrites an existing key's role: a claim naming an admin phone's key would demote it once let in, and one naming the invitation key would make a member key everyone holding the link has | **Confirmed in the code** (`store.rs` `add`). The phone now makes every request from its own key, proven by TLS, and shows the secret inside. The door refuses the keys of the home's phones, removed ones, the home's and its own, and letting in never touches an existing entry |
| 5 | **Silent lock-out at the relay**: every holder shared the invitation key, the relay delivers only to the newest connection of a key, and iroh's client only logs `SameEndpointIdConnected` and does not reconnect, so anyone holding the link could keep the person out for the invitation's whole life, unnoticed | **Confirmed in the sources** (`iroh-relay` `Clients::register`, `send_packet`; iroh's relay actor only warns). The shared key is gone (finding 4's answer). The door admits any relayed key into a small pool, which is safe because it has no address to hand over and answers nothing without the secret. Once a phone has answered, a pool of its own keeps it from being crowded out. What is left (taking the door's handshakes before anyone answers) is stated, with who can already do as much |
| 6 | **The door's hook was not specified**, and "TLS then fails" was wrong: iroh registers a connection under the key TLS proved and never compares it with the key the relay stamped, so a forged stamp gets a handshake that succeeds under the relay's own key | **Confirmed in the sources** (`conn_from_noq_conn`). The hook is specified: the phone is the key TLS proved (`remote_id`), never the stamp; a test uses a relay double that stamps another key. The wording is corrected |
| 7 | **A stolen admin phone with the PIN could change the PIN** from away, so that the household could no longer remove what it let in, nor the stolen phone; the tablet has no reset short of setting the home up again | **Confirmed in the code** (`PUT /api/v1/settings-pin` is open to admin phones). The PIN is changed only at the panel (pull request 2), in the proposed rule 8 and in decision 4 |
| 8 | **"Guests only from away" was not limited to 31 days**: with the PIN a guest's end can be any date | **Confirmed in the code** (`needs_pin`, `MAX_GUEST_STAY_WITHOUT_PIN`). A guest by invitation lasts at most 31 days whatever the PIN |
| 9 | **The pairing page is a single point of trust**: whoever serves it could add a script that reads the fragment of every invitation opened in a browser | **Agreed.** In "Who learns what", in the threat model, and a condition before invitations ship: the domain is the project's, with the policy sent as a header. A stolen invitation still needs the number |
| 10 | **The notice said "{{name}} opened the invitation"** even when someone else had, priming the admin to accept a number by message | **Agreed.** "A phone opened {{name}}'s invitation", and the wrong-number sentence says "a different number, or none" |
| 11 | **An older app would say "not a VESTA code"**, not "needs an update": the payload with four relay URLs is over 201 bytes, and `from_link` refuses longer text before reading the version | **Confirmed in the code.** Relays are written as host names and cut to fit 201 bytes (162 with n0's four), and the first pull request makes `from_link` read the version first |
| 12 | **An invited guest could never connect while guests are for use at home only** (then the default, `GuestReach::AtHome`), and its door would stay open | **Confirmed in the code** as it was then. Since then the owner decided that guests can use the home from away (`GuestReach::Anywhere`, now the default), so "A guest" is offered. A guest invitation is still refused on a home set to `AtHome`, which nothing offers |
| 13 | **Looking without a tap**: any web page can make the system open an invitation, and VESTA would reach relays the attacker named, telling them the phone's address and that VESTA is installed | **Agreed.** Nothing goes out before "Open". The secret is never saved on the phone (iOS backs up the app's data folder) |
| 14 | **Restart races**: a door that revealed and then crashed before saving would reopen the invitation to a second claimant; the end time and the wrong-number count were not said to be saved, nor the clocks used | **Agreed.** The claim, both values and the count are saved before `Revealed`; the end is held by the wall clock never earlier than the latest time seen, and the monotonic clock within a run |
| 15 | **The home's opaque id was given to anyone holding a link**, an identifier only its phones had | **Agreed.** The `Offer` carries an HMAC of the id with the door's id, which only the home's phones can recognise |
| 16 | **Wording that overstated**: "works for at most 24 hours" while a claimed door stays up to 48; "learns nothing but its name and role" left out the guest's end and the relays; "`Used` for everything" contradicted "idempotent" | **Agreed.** "Can be answered for at most 24 hours"; what the phone learns is listed in full; a claim is never idempotent now (finding 1) |
| 17 | **The relay's queue toward the door can be filled** by anyone who knows its id, with made-up keys | **Agreed; stated** next to the gate, with who can already do as much |
| 18 | **A household relay with access control** (only listed keys carried) would not carry the door or the newcomer | **Agreed.** Invitations are not offered with such a relay until the home can tell it to admit them |

## Corrections after the home's endpoint for away was built
The other worker compared this document with what #36 built. Each point was checked against the code; the document is corrected above, and where the code had to change for it, that is in pull request 1.

| # | The document said | The code | Corrected to |
|---|---|---|---|
| 1 | At most 4 relays, "as for a home's relays", and 0 refused | `away::RelayList` allows up to 6 (`MAX_RELAYS`); its payload form accepts 0, as its other forms do (an empty list is how "switched off" is told) | Up to 6, as many as fit in 201 bytes. The invitation's reader refuses an empty list itself, since `from_bytes` has to accept one |
| 2 | Relays as "plain host names" | `host[:port]`, the host a name **or an IP address** (IPv6 in brackets) | `host[:port]`, a name or an address, everywhere the link is described |
| 3 | (Not said.) A link's relays only have to be on the internet if someone checks | `RelayList::received` drops relays pointing inside a network (private, shared, link-local, loopback, documentation addresses, `localhost`, single-label and local names), but `from_bytes`, the form an invitation carries, checked form only | **The code changes: `from_bytes` gains `received`'s rule**, rather than leaving it to the invitation's reader. The payload form exists only to be read from a link, so no reader of it has a reason to skip the rule, and a later one cannot forget it. Loopback is accepted only in the link crate's own unit tests, where iroh's relay for tests is on 127.0.0.1; every other build refuses it, which a test outside the crate pins. The phone also resolves relay names keeping global addresses only |
| 4 | "Pull request 2 (the home's endpoint with relays…)" | #36 added **a second endpoint** for away, with the home's key and its relays; the endpoint on the home network has none | "The home's endpoint for away", in [section 4](#why-not-one-of-the-homes-own-endpoints), [section 5](#5-what-does-not-change) and the plan's prerequisites |

## Adversarial review of step 1's code
Before hand-in, a separate reviewer was given only this document, `AGENTS.md`, the code, the tests and iroh's sources, and told to get in uninvited, take someone else's invitation, grind the number and keep a door open after it closes. It worked in a worktree of its own, proved each finding it could with a test there, and changed nothing in the branch.
- **What it found holds:** one draw per invitation (the claim saved before the value is revealed, concurrent claims each committed and only the saved one revealed, a restart gives the same value, a fake door cannot steer the number); nothing of the home before being let in, and `LetIn` only to the claimant's TLS key while it is a current phone; no address at the door; the hook judges by `remote_id`, never the stamp, and refuses the home's, the door's, listed, removed and other claimants' keys at the hook and again when the claim is saved; `add_invited` never touches an existing key; admins refused, guests capped; every way an invitation leaves the book reaches its door, and even a lingering door answers nothing the book does not hold; no early data on either side; a link's relays never inside a network in any spelling tried; strangers take at most the door's pool; the home's own gate unchanged.
- **What it found wrong**, each answered in the code with a test that fails without the fix:

| # | Finding | Answer |
|---|---|---|
| 1 | **Break: a crafted link made a phone lose a home.** Homes' and invitations' keys share the keystore's names; a link whose door was the key of a home the phone has (known from a photographed code or a former phone) overwrote that home's key when kept, and forgetting the invitation deleted it | **Confirmed; fixed.** `homes.json` lists the doors whose keys it kept for invitations; a door that is a home's key, or that has a key the file does not account for, is refused before anything is written, and only listed names are ever removed (`a_link_never_takes_a_homes_key_and_is_answered_once`). The key is kept at "Join", not at "Open" |
| 2 | **Opening the same message again spoiled one's own claim**: a new key under the same door, `Used` shown to the invited person, "someone else tried" told to the admins; against a fake door that broke off, a second value was sent | **Confirmed; fixed.** A door this phone opened, answered or is done with (the last 64) is refused before anything is kept or sent; `keep_claim` refuses a second claim; a look from the claimant's own key raises no "someone else" event (`an_invitation_is_used_once`, the main story) |
| 3 | **Switching "away" off while an invitation was being made left it open** (it was kept after the cancel-all), and could be answered and let in with no relays; likewise a phone removed while its invitation was being made | **Confirmed; fixed.** Under the home's lock, just before keeping it, the door's invitation is checked again: still reachable from away, the inviting phone still listed and not removed (`nothing_is_kept_for_a_home_switched_off_meanwhile`) |
| 4 | **A restart with the clock set back gave an invitation its time again**: the book saved the latest time seen only with other changes | **Confirmed; fixed.** The tick saves it at most once a minute while invitations are open, and the book starts from the later of its own time and the list of phones' (`a_restart_with_the_clock_back_gives_no_time_again`) |
| 5 | **Saves lost to a crash or a full disk**: a crash between the list of phones and the invitations left the phone listed but the invitation "answered", so it never collected `LetIn`; a cancel or refusal that could not be saved came back after a restart | **Fixed for both.** At start, an answered invitation whose claimant is already listed as invited counts as let in (`a_crash_while_letting_in_leaves_the_phone_let_in`). A cancel or refusal that cannot be saved holds at once, is saved again on every tick, and the caller is told (`Storage`, as removing a phone does: `a_cancel_that_cannot_be_saved_still_closes_the_door`). **Left:** a wrong number's count lost when the disk stays unwritable through a restart; only an admin types numbers, so it gives an attacker nothing |
| 6 | **The door's id in `Debug` and in the logs**: the phone's `Offer` printed it, the door's value printed in a derived `Debug`, and iroh logs every endpoint's id at debug level when it binds | **Fixed in the code** (`Offer` and the value redacted). **Stated:** iroh logs the door's id like any endpoint's; it opens nothing without the secret, and at most lets the reader take the door's few handshakes, as the relay operator can |
| 7 | **The text promised what the code did not do**: "'Not now' keeps nothing" (the tested flow kept the key at "Open"), and "a phone that did not get a valid `Revealed` asks `Status`" (a door that refuses after the value ends it at once) | **Corrected.** The key is kept at "Join"; section 4 says what happens when the connection is lost, and what when the door refuses |

## Adversarial review of step 2's code
A separate reviewer was given the design, `AGENTS.md`, the diff and the tests, and told to make an invitation without the PIN, let a phone in without the number or with a guessed one, change the PIN from a phone, and hide a notice from the other admins. It worked in a worktree of its own and proved what it could with tests there. **None of the four fell**:
- invitations are off for every real hub, and need an admin and the PIN;
- the link is only in the `201`;
- the number gets three tries, counted under the link's lock, with the PIN first;
- no path changes the PIN from a phone;
- the viewer is only ever the caller's identity.

It found weaknesses, all answered with a test:

| # | Finding | Answer |
|---|---|---|
| 1 | **Notices lost when the Hub fell behind**: the task that keeps them shared the link's bounded channel with chatty events and wrote the file for each notice; a lag was only logged (31% lost in a "make 4, cancel 4" loop on the simulated link) | The task records in memory only; another writes the file, off that path. The link buffers 1024 events per receiver. A lag becomes a `notices_missed` notice. A first use from away at start is kept for the first receiver too |
| 2 | **A flood pushed out who was let in**: past the cap, "answered" and "not let in" (which a thief with the PIN can repeat) drove out the let-in | The cap never drops a let-in, a first use from away, invitations lost or notices missed; only the repeatable kinds go |
| 3 | **Nobody recorded who let a phone in, refused or cancelled**: only "made" said who | `let_in`, `refuse_invitation` and `cancel_invitation` take who acts; it is in each notice, and the phone keeps `let_in_by`. "Remove them too?" covers the phones a phone let in |
| 4 | **"Remove them too?" missed a phone let in while the PIN was checked** (a race of a few milliseconds) | It looks again once the phone is gone, when nobody new can join through it. A phone found only then is removed without asking again only if the PIN was already checked, or if it is a guest |
| 5 | **"Remove them too?" stopped at a save that failed**, and could not be retried (the phone was gone already) | A removal not yet saved has still happened: it goes on, and answers `save_failed` at the end |
| 6 | **The panel would take a phone let in from away for the one scanning its code** (`PhoneAdded`) | A let-in is announced as the invitation's own event and a plain "the list changed", never `PhoneAdded` |
| — | Smaller: a clock jump wiped notices; an unreadable file would be overwritten; the dev route had nothing to answer under `--dev`; the simulated link did not check the inviting phone; the headless hub's panel is a phone | Kept kinds the panel has not seen survive a clock jump; an unreadable file is left alone; `--dev`'s simulated phones turn invitations on; the simulated link checks the inviter; the headless case is stated above for the owner |

## Adversarial review of step 4's code
A separate reviewer had the design, `AGENTS.md`, the diff and the tests, and was told to make the phone send something before "Open", leak the secret, the number or the claim's values, send two values for one invitation, let a door make the phone lose or replace a home or key, and leak the test seam into real builds. It found no second value for an invitation (the claim is kept before the value leaves, and nothing retries after it), no secret in a log, the page or `homes.json`, nothing sent before "Open", and the seam off in every app build, release builds refusing it. It found these, each answered with a test that fails when the answer is undone:

| # | Finding | Answer |
|---|---|---|
| 1 | **A door's "let in" could overwrite this phone's key for another invitation**: the home's key is a name the door chooses, and `add_invited` checked it against homes, not against the invitations' keys | `add_invited` checks, saves the key and keeps the home in one step under the file's locks, refusing a name an invitation holds or a key the keystore holds unaccounted for (both guards tested) |
| 2 | **The follower could ask a door in a loop** (233 times in 5 s) when a let-in could not be kept, or a door answered at once every time | At least 2 s between questions; a let-in not kept yet backs off like a door that did not answer |
| 3 | **A "Join" that never reached the door, then the app killed, burned the link** (`Spent`) and left the key | Let go at the next start (`Homes::drop_all_unanswered`): its door never got a value |
| 4 | **Weak tests**: "nothing before Open" counted only the code's own calls; "Not now" after a failed "Join" never joined | The seam counts every dial to a door; a test joins a cancelled invitation, retries with the same key, lets go, and restarts |
| 5 | Smaller: no re-check at "Open"; the door's name shown for a home already here; no bound on links held | Checked again at "Open"; this phone's own name for the home (anything else is "didn't work"); at most 8 held |

**Found while answering it, in step 1's door:** a question held at the door while its invitation ended, or was cancelled, got "not yours", which the phone reads as "This invitation didn't work". The door now remembers the end while it holds a question: past it, "ended"; before it (a cancel), it closes without a word, as a cancelled door does. `every_way_of_not_being_let_in` holds a question through both (the cancel fails without the fix).

## Sources: what was verified and where
Read for this design: iroh 1.5.0, iroh-base 1.5.0, iroh-relay 1.5.0 and rustls 0.23.46, the versions in `Cargo.lock`, from the cargo registry. Statements already verified for [`away-from-home.md`](away-from-home.md) are cited there and not repeated. Nothing was sent to n0's relays or DNS service from this machine.

| Statement | Where |
|---|---|
| `Builder::clear_ip_transports` removes every IP transport; `clear_relay_transports` every relay transport | `iroh-1.5.0/src/endpoint.rs` (`clear_ip_transports`, `clear_relay_transports`) |
| Without IP transports there is no QUIC address discovery ("If there are no IP transports configured, then we don't set a QuicConfig") | `iroh-1.5.0/src/socket.rs` (`has_ip_transports`, `qad_config`) |
| An endpoint's direct addresses come from the port mapper (not compiled in here), QUIC address discovery's global addresses, its IP sockets' local addresses, and addresses configured by hand: none of them exists without IP transports | `iroh-1.5.0/src/socket.rs` (`update_direct_addresses`, `collect_local_addresses`, `ip_bind_addrs`); `src/net_report/report.rs` (global addresses from QAD reports only) |
| A new connection is given the endpoint's current direct addresses as NAT traversal candidates | `iroh-1.5.0/src/socket/remote_map/remote_state.rs` (`local_candidates`, `update_qnt_candidates`, called when a connection is added) |
| A connection is registered under the key TLS proved, its candidates added, then `after_handshake` runs; the key the relay stamped is not compared with it | `iroh-1.5.0/src/endpoint/connection.rs` (`conn_from_noq_conn`, `static_info_from_conn`) |
| A relay keeps one active connection per key: a newer one replaces it, the older is told `SameEndpointIdConnected` and kept inactive; packets go to the active one only, and are dropped for a key not connected | `iroh-relay-1.5.0/src/server/clients.rs` (`Clients::register`, `send_packet`) |
| iroh's client only logs `SameEndpointIdConnected` | `iroh-1.5.0/src/socket/transports/relay/actor.rs` (the `Status` arm) |
| An endpoint sends through a relay URL that is not in its own relay map (only an access token is looked up there) | `iroh-1.5.0/src/socket/transports/relay/actor.rs` (`active_relay_handle`, `start_active_relay`) |
| n0's four relays and their host names | `iroh-1.5.0/src/defaults.rs` |
| The server requires a client key on every handshake (client authentication offered, and so mandatory, by rustls's default) and checks its signature | `iroh-1.5.0/src/tls/verifier.rs` (`ClientCertificateVerifier`); `rustls-0.23.46/src/verify.rs` (`client_auth_mandatory` defaults to `offer_client_auth`) |
| Servers accept early data at the TLS layer; clients keep session tickets and send early data unless the endpoint keeps none (`max_tls_tickets`) | `iroh-1.5.0/src/tls.rs` (`max_early_data_size`, `enable_early_data`, `resumption`), `src/endpoint.rs` (`max_tls_tickets`) |
| The endpoint's relay is part of its address once it has one (`watch_addr`); `online` waits for it | `iroh-1.5.0/src/endpoint.rs` (`addr`, `watch_addr`, `online`) |
| TLS keying material can be exported from a connection (not used: [section 7](#7-alternatives-and-why-not)) | `iroh-1.5.0/src/endpoint/connection.rs` (`export_keying_material`) |
| Relay-only endpoints reach a home through iroh's relay for tests on loopback | `crates/vesta-link/src/host/gate_tests.rs` (the phones built with `clear_ip_transports`) |
| An Android intent hands the app the whole link, fragment included | `PairingLinks.kt` (`encodedFragment`); checked on the emulator ([`pairing.md`](pairing.md), "Checked on the Android emulator") |
| `from_link` checks the length before the version; an unknown version is `JoinOutcome::Outdated` | `crates/vesta-link/src/payload.rs` (`from_link`, `MAX_PAYLOAD_LEN`); `apps/tauri/src-tauri/src/phone/state.rs` (`outcome_of`) |
| `RelayList` holds up to 6 relays; its payload form accepts an empty list and, before pull request 1, checked form only; `received` drops relays inside a network | `crates/vesta-link/src/away.rs` (`MAX_RELAYS`, `from_bytes`, `received`, `reachable_from_anywhere`) |
| The home's endpoint on the home network has no relay (`RelayMode::Disabled`); a second endpoint with the home's key, its relays and IP sockets on any port serves `vesta/api/1` only | `crates/vesta-link/src/host.rs` (`LinkHost::start`); `crates/vesta-link/src/host/away_endpoint.rs` (`AwayCtl::endpoint`) |
| `PhoneStore::add` overwrites an existing key's role and end; `Homes::add` replaces an entry with the same home key | `crates/vesta-link/src/store.rs` (`add`); `crates/vesta-link/src/homes.rs` (`add`, `add_entry`) |
| A guest stays at most 31 days only without the PIN; the PIN can be changed by any admin, phones included | `crates/vesta-hub/src/phones.rs` (`needs_pin`, `MAX_GUEST_STAY_WITHOUT_PIN`, `set_pin` behind `admins_only`) |

**Not verified, and said where used:**
- that a relay-only endpoint runs no QUIC address discovery at run time: iroh's report is behind an unstable feature (`unstable-net-report`), which this project does not turn on for a test. The door has no socket and no direct address at all (`invite_tests.rs`, `the_door_has_no_address_at_all`), and iroh runs the discovery only with an IP transport (`socket.rs`);
- that iOS hands a universal link's fragment to the app (Apple documents the whole URL; not run, since the domain has no file yet);
- what each messenger's preview fetches, and whether mail rewriters keep the fragment;
- the cost of up to five endpoints in the home's process on a wall tablet.
