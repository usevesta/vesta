# Notifications to phones

Status: **design, docs only; nothing built. Revised after an adversarial review ([findings](#adversarial-review)), and again on 2026-12-01 for the project's own server ([`project-server.md`](project-server.md)): by the owner's direction, iPhones and Android phones with Google's services get notifications through the project's service (decision 1(c), now recommended), and Android phones without Google's services through ntfy as designed here (decisions 2 and 3, now for those phones only).** Where this document says iPhones get no notifications, or that every Android phone goes through ntfy, [`project-server.md`](project-server.md) replaces it; everything else here (the events, the words, the encryption and the home's signature, the home's queue, lives and limits) stands and is built on there. It follows `AGENTS.md` ("Push notifications: ntfy first (self-hostable). An APNs relay is a later concern") and the roadmap's v1.1 line. Statements about ntfy, UnifiedPush and Apple carry where they were verified ([Sources](#sources-what-was-verified-and-where)); nothing here rests on memory of them. The owner's decisions are [section 7](#7-decisions-for-the-owner); the plan is [section 8](#8-the-implementation-plan).

## Why now
- **Invitations** ([`invitations.md`](invitations.md)) announce every addition, every answer and every refusal to every admin. Today that can only be the panel's banner and the list in `notices.json`, seen when someone looks.
- **Reaching the home from away** ([`away-from-home.md`](away-from-home.md)) tells admins the first time each phone uses the home from away (`PairingAlertKind::UsedAway`), the same way.
- **A doorbell** (v2) needs it most: a ring nobody hears from the garden is a ring missed.
  - **While someone has VESTA on a phone's screen** that is covered without any push service: the ring comes over the link's WebSocket and the phone shows a notice of its own, with a vibration ([`phone/doorbell.ts`](../../web/src/phone/doorbell.ts)). **With VESTA closed or off screen** (another app, the phone locked or in a pocket) it still waits for the owner's decisions ([section 7](#7-decisions-for-the-owner)).

## What is already decided
Not reopened here; the design is built on it.
- **`AGENTS.md`:** ntfy first, self-hostable; an APNs relay later, and APNs keys never in this repository. Push delivery is an optional external service and must never be needed for the home to work (the first bullet, and rule 7).
- **Rule 7:** a doorbell rings in the house with or without VESTA, with or without the internet. A notification is an addition, never the way the house is told.
- **Rule 8 and the glossary:** no server, address, topic or token is ever shown. The API never exposes device secrets.
- **The notices** ([`invitations.md`](invitations.md), "What the others are told, and where"): the home keeps them, each viewer has its own "seen", the panel shows unseen ones. "With ntfy later, the same notices are also pushed. Nothing here waits for it." A notification is a pointer to a notice, never a replacement for one.
- **The dependency question** ([`away-from-home.md`](away-from-home.md), decision 5): the default service lives in one place; a household's own service is a setting that replaces it.
- **Per home, per phone:** a phone holds a separate key per home so that a relay cannot link homes that share a phone ([`pairing.md`](pairing.md)). Push addresses are per home too, but that does not stop a push server from linking homes ([section 2](#what-each-party-learns)).

## The design in one paragraph
When something an admin must know happens (a phone added or removed, an invitation answered, a refusal, a phone's first use from away, the settings PIN changed), the home sends one short notification to each admin phone that has notifications on, through a push server: ntfy.sh by default, or the household's own ntfy server. Each phone, for each of its homes, gets its own random address at that server, set up by itself when it joins and refreshed every time it connects; the person never sees it. On Android, VESTA's app gets that address from the ntfy app through UnifiedPush. Every message is padded to one size, signed by the home and encrypted for that one phone (RFC 8291). The push server sees when and to which address, never what. VESTA's app drops anything it cannot decrypt or verify, and shows a sentence such as "A phone was added to your home". Tapping it opens VESTA on the home's notices, read from the home over the link. **iOS cannot work this way**: only ntfy's own iOS app can receive ntfy's pushes, and it subscribes by a topic typed by hand. iOS phones therefore get notifications only once the project runs its own push relay ([decision 1](#7-decisions-for-the-owner)); until then they see the notices in VESTA, as today. Without the internet nothing is sent and nothing at home changes.

## 1. What a household gets

### Which events, to whom
| Event | Who is told | Already exists as |
|---|---|---|
| A phone was added (with the code on the panel, or let in from an invitation) | Admins | the pairing announcement (`pairing.md`, principle 6), notices "let in" |
| A phone opened an invitation (it waits for the number) | Admins | notice "answered" (`invitations.md`) |
| Someone else tried to use an invitation | Admins | notice "a second phone tried" |
| A phone was not let in (an admin said no, three wrong numbers) | Admins | notice "not let in" |
| A code shown on the panel was used by a second phone | Admins | `PairingAlertKind::CodeReused` |
| A phone used the home away from home for the first time | Admins | `PairingAlertKind::UsedAway` |
| The settings PIN was changed | Admins | `PairingAlertKind::PinChanged` |
| A phone was removed, or its role changed | Admins | the list of phones (`phones.rs`) |
| "Use it away from home" was switched off, or the home's push server changed | Admins | the settings (`away-from-home.md`, section 2; [section 5](#5-the-default-service-and-a-households-own)) |
| Someone is at the door (v2, with the doorbell) | Everyone who lives there and guests, each phone's choice | not yet |

**Not notified:**
- Invitations made, cancelled or ended unused: they are the admin's own action or nothing happening, and they stay in the notices.
- Members and guests: nothing until the doorbell.

**Every admin phone is told, including the one that acted.** The home cannot tell a phone from a copy of its key, so leaving out "the phone that did it" would hide a copy's actions from that very admin. In a home with one admin, no one would ever be told that a copy used the home from away. The phone hides only a notification for an action it knows it made itself: the answer to its own request carries the notice's id. A first use from away is never hidden.

### The words
The notification is a sentence by kind, with the home's name and never a person's name. The details are in VESTA when it opens. `{{home}}` is the name the phone gave the home. On the lock screen the phone shows only the fixed sentence, unless the person's own setting allows private content there. This uses Android's `VISIBILITY_PRIVATE` with a public version: "Something happened at your home. Open VESTA to see it." / "Ha pasado algo en tu casa. Abre VESTA para verlo.".

| Kind | English | Spanish |
|---|---|---|
| Added | "A phone was added to {{home}}" | "Se ha añadido un móvil a {{home}}" |
| Invitation answered | "A phone opened an invitation to {{home}}. Check it before letting it in." | "Un móvil ha abierto una invitación a {{home}}. Compruébalo antes de dejarlo entrar." |
| Second phone tried | "Someone else tried to use an invitation to {{home}}" | "Otra persona ha intentado usar una invitación a {{home}}" |
| Not let in | "A phone wasn't let into {{home}}" | "No se ha dejado entrar a un móvil en {{home}}" |
| Code used twice | "Someone else used the code shown on the wall panel of {{home}}" | "Otra persona ha usado el código que mostró la pantalla de {{home}}" |
| First use from away | "A phone used {{home}} away from home for the first time" | "Un móvil ha usado {{home}} fuera de casa por primera vez" |
| PIN changed | "The settings PIN of {{home}} was changed" | "Se ha cambiado el PIN de ajustes de {{home}}" |
| Phone removed | "A phone was removed from {{home}}" | "Se ha quitado un móvil de {{home}}" |
| Role changed | "A phone's access to {{home}} changed" | "Ha cambiado el acceso de un móvil a {{home}}" |
| Away switched off | "{{home}} can no longer be used away from home" | "{{home}} ya no se puede usar fuera de casa" |
| Push server changed | "Notifications from {{home}} will now come another way" | "Los avisos de {{home}} llegarán ahora de otra forma" |
| Doorbell (v2) | "Someone is at the door of {{home}}" | "Hay alguien en la puerta de {{home}}" |
| Several at once (collapsed) | "Several things happened at {{home}}. Open VESTA to see them." | "Han pasado varias cosas en {{home}}. Abre VESTA para verlas." |

Tapping any of them opens VESTA on that home's notices (for the doorbell, on the door). The notice there carries the names and times, read from the home over the link, as today.

### Getting them, by itself
**Android, with the ntfy app installed.**
- **When it happens:** when a phone joins a home, and at every start of VESTA for every home it has, VESTA asks the phone's push app for an address for that home (UnifiedPush registration, one per home: [section 3](#3-the-phones-what-just-works-means-on-each)). Asking again is harmless: the push app hands back the same address while it has one. VESTA asks again whenever the push app reports a new address or drops one.
- **Kept fresh on the home:** VESTA sends the address and its encryption keys to the home over the link on every connection, and the home replaces what it had. So a reinstalled ntfy app, cleared data or a lost key mends itself the next time the phone connects. The home drops a registration not refreshed in 30 days.
- **Nothing is typed or shown.** With one push app installed, no question is asked. With several, Android's UnifiedPush asks once which to use: "Users can set a default distributor or make applications ask the user which distributor should be used" (UnifiedPush).
- **The system permission** (Android 13 and later) is asked at that moment, while VESTA is open, because it cannot be asked when a notification arrives with the app closed. A phone counts as "on" for the home only once the permission is granted.
- **One push server per phone:** the ntfy app registers with its own default server. A phone whose homes use different push servers gets notifications only from the homes on that one ([section 5](#5-the-default-service-and-a-households-own)).

**Android, without it.** VESTA says once, in the phone's notification settings and nowhere else:

| English | Spanish |
|---|---|
| "To get notifications on this phone, install the free app ntfy from your app store. VESTA uses it to receive them. You don't need to set anything up in it." | "Para recibir avisos en este móvil, instala la app gratuita ntfy desde tu tienda de apps. VESTA la usa para recibirlos. No tienes que configurar nada en ella." |

"ntfy" is an app's name, as "V2C's app" is: allowed by the glossary. The second way, VESTA keeping a connection of its own, is [decision 2](#7-decisions-for-the-owner).

**iOS.** Not by itself, through ntfy ([section 3](#ios)). Until decision 1 changes it, VESTA says:

| English | Spanish |
|---|---|
| "This phone can't receive notifications from VESTA yet. What happens at your home shows in VESTA when you open it." | "Este móvil aún no puede recibir avisos de VESTA. Lo que pasa en tu casa se ve en VESTA al abrirla." |

### Turning them off, per phone
- **On the phone, per home:** "Notifications" / "Avisos", on by default once the phone can receive them. Switching it off tells the home over the link, and the home stops sending to that phone at once. The registration stays, so switching it on again needs nothing more.
- **The phone's own setting** (Android's notification settings for VESTA) also silences them. VESTA reads it (`areNotificationsEnabled`, and Android's block-state broadcast on Android 9 and later; not verified here beyond the review's reading) and tells the home on its next connection. The home then stops sending, which also means less for the push server to see.
- **Removing a phone** deletes its registrations on the home at once, and so does a guest's end. Every queued message checks the registration and the phone's role again before it is sent. Nothing is sent to a removed or demoted phone, whatever it still knows.
- No admin can switch another person's phone on or off, and the panel has no notifications of its own (it is where the banner is).

## 2. Where messages go through, and what each party learns

### The path
The home → over HTTPS → the push server (ntfy.sh, or the household's own ntfy) → the phone's push app (ntfy) → VESTA's app on the phone. The home only ever opens outgoing HTTPS connections, to one host; it never listens for the push server (rule 2 is untouched).

### The address: one per phone, per home
- **On ntfy, an address is a topic, and the topic is the password.** ntfy says: "Because there is no sign-up, the topic is essentially a password, so pick something that's not easily guessable" (publish docs), and "If you don't have ACLs set up, the topic name is your password" (FAQ). Whoever knows a topic on ntfy.sh can read it and publish to it.
- **So there is no shared topic for the home.** Each phone gets its own, per home:
  - a removed phone knows only its own, and the home stops publishing to it;
  - one leaked topic exposes one phone's notifications for one home.
- **Per-home topics do not stop a push server from linking homes.** The ntfy app keeps "one connection per base URL" and groups "all topics together" (`SubscriberService.kt`, ntfy-android). So ntfy.sh sees the topics of every home on a phone, and of the phone's other apps that use ntfy, in one connection from one IP address. With ntfy.sh as the default, this cannot be prevented. A household's own server stops it for that home only.
- **With UnifiedPush, the push app chooses the topic.** The ntfy app makes it `up` and 12 characters from `[A-Za-z0-9]` with `SecureRandom`, about 71 bits, and the address is `https://<server>/<topic>?up=1` (`BroadcastReceiver.kt`, `Util.kt`, ntfy-android). An address is at most 1000 bytes (UnifiedPush's Android spec). Neither VESTA nor the person picks it.
- **Protection on ntfy.sh is the topic's randomness alone.** ntfy.sh has accounts and access tokens, but a token gives "full access to the user account" (config docs).
- **A household's own server can restrict writing, but not reading between phones.** It can set `auth-default-access: deny-all`, with the home's own user writing (config docs, "Access control"). Phones read their `up…` topics, whose names they do not choose, so read access must be granted on `up*`, which lets any phone with an account read any other's topic. Encryption and the home's signature (below) keep that harmless. The ntfy app also needs a user and password typed in for a protected server, which goes against "nothing to type" ([section 5](#5-the-default-service-and-a-households-own)).

### What is in a message
- **The content is encrypted for one phone, end to end.** UnifiedPush requires it: "Push notifications are encrypted following RFC8291", and a push message "MUST be an encrypted content that follows RFC8291" (`AND_3.1.0`). The phone's VESTA app makes the keys and gives the public half and the auth secret to the home over the link. The home encrypts (`aes128gcm`); only that phone's VESTA can read it.
- **ntfy itself has no end-to-end encryption.** Issue #69 is still open, nothing shipped. A maintainer's last visible comments are from July 2022, and a 2024 comment says the server can read messages. With UnifiedPush that does not matter: ntfy carries ciphertext. On the server, a UnifiedPush message, or any message sent with `Content-Encoding: aes128gcm`, sets `firebase = false` (`server.go`), so it never goes through Google.
- **Encryption does not prove who sent it, so the home also signs.** RFC 8291 needs only the phone's public key and auth secret, which sit in the home's folder (`push.json`) and in the UnifiedPush connector's preferences on the phone. Anyone with either, plus the topic, could send valid ciphertext. So the payload carries a signature by a key of the home's own, used for nothing else: Ed25519, `push.key` in the home's folder, with its own label inside what is signed. The phone receives its public half over the link when it registers. The phone shows a message only if all of these hold:
  - it decrypted;
  - the signature verifies;
  - the home id is the home of the registration it arrived on;
  - it has not shown that notice id before.

  Otherwise it is dropped, with nothing shown.
- **Drop what did not decrypt.** The UnifiedPush Android connector does not drop a message it cannot decrypt. It passes it on as plain text: `PushMessage(message, false)`, "Could not decrypt message, trying with plain text" (`MessagingReceiver.kt`, UnifiedPush android-connector). VESTA must check `decrypted` and drop anything that is not, with a test that a plain payload is never shown.
- **Inside the ciphertext:**
  - **What:** the kind, the notice's opaque id, the home's opaque id, the time, and the signature.
  - **No words:** no name, no text. VESTA's app writes the sentence in the phone's language.
  - **One size:** every payload is padded to 512 bytes (`aes128gcm`'s own padding), so the size does not tell the kind. That is well under UnifiedPush's 4096-byte limit (3993 bytes of cleartext).
- **Priority** is sent in the clear to ntfy (a header), so it would tell the server which kind is urgent. Every message goes at the same ntfy priority, and the urgency is the phone app's to decide from the decrypted kind.

### What each party learns
| Who | What they learn | What they never learn |
|---|---|---|
| The push server's operator (ntfy.sh by default) | **Per message:** the home's public IP address, the phone's topic, the time. **Per phone:** its IP address all day, because the ntfy app holds its own connection (UnifiedPush messages never go through Firebase; [section 3](#android)). Since v2.37, ntfy.sh also keeps each UnifiedPush topic's subscriber in its database, not only in logs (release notes). ntfy says "the logs do contain topic names and IP addresses" (FAQ). **From that it can infer:** <br>- when each person is at home (their phone's IP equals the home's);<br>- where they are when away;<br>- which homes share a phone (one connection, above);<br>- which of the phone's other apps use ntfy;<br>- how many phones a home notifies;<br>- the kind from who is notified (admins only, or everyone for a doorbell), so which topics are admins'. | What happened, who, the home's name. |
| Anyone who learns one phone's topic (from that phone's ntfy app or its export file, or the home's folder) | They can subscribe and see when that phone is notified, and read back the last 12 hours of timings from ntfy's cache. They can publish to it and use up that phone's rate limit ([section 4](#rate-limits)). | The content, and they cannot make the phone show anything: no key, no signature. |
| Google (Firebase) | Nothing from this path: UnifiedPush messages are not forwarded to Firebase (`server.go`). | — |
| Apple | Nothing: no iOS path until decision 1. | — |
| The home's DNS resolver, a network observer | When the home looks up and talks to the push server: the timing of events. | Anything inside. |
| Someone near the phone | The fixed sentence on the lock screen, or the kind and the home's name if the person's setting shows private content there. | Names, details. |

### Is "Something happened at your home" good enough, and what is lost
The brief's floor was a fixed sentence ("Something happened at your home: open VESTA"), with every detail fetched over the link. **With end-to-end encryption the floor can be higher without telling the server more**: the kind is inside the ciphertext, so the phone can say "A phone was added" or "Someone is at the door". What the server still learns is the same either way: **when, how often, to which phones**.

What is lost:
- **Timing and presence are never hidden.** A server that sees the doorbell's notifications sees when people come to the door, and when a home is busy. A server that holds each phone's connection all day sees when each person is at home. Only the household's own server removes that, and best of all one reachable at the home ([section 5](#5-the-default-service-and-a-households-own)). Padding with dummy messages would cost the rate limits and battery it is meant to save, and is not proposed.
- **Details need the link.** The names and times come from the home when VESTA opens. A home with no internet (or switched off) sends nothing anyway.
- **On a path without encryption** (the ntfy app showing the text itself, iOS option (b) of decision 1), only the fixed sentence would be safe. Then the person cannot tell a doorbell from a new phone without opening VESTA. That is one reason that path is not recommended.

## 3. The phones: what "just works" means on each

### Android
There are three ways a message can reach an Android phone through ntfy:

| Way | Who receives | The person must | Battery, and what shows | Content |
|---|---|---|---|---|
| **(a) UnifiedPush, the ntfy app as distributor** | VESTA's app (ntfy forwards it; ntfy never shows a UnifiedPush message itself, `NotificationDispatcher.kt`) | install ntfy once (and, with several push apps, pick it once) | The ntfy app keeps a connection: UnifiedPush messages are never sent through Firebase (`server.go`: `firebase = false`), and its UnifiedPush subscriptions are always instant ("No Firebase, always instant!", `BroadcastReceiver.kt`). ntfy's instant delivery is "a foreground service, which you'll see as a permanent notification" (phone docs) and "consumes about 0-1% of battery in 17h of use (on my phone)" (FAQ). This is shared by every app using ntfy. | Encrypted, and signed by the home |
| **(b) VESTA keeps its own connection** to its topics on the push server | VESTA's app | nothing | VESTA becomes the foreground service, with its own permanent notification and the same kind of cost. One connection per home, so VESTA itself never shows two homes' topics together; the server still sees one IP address for both. | Encrypted, and signed by the home (VESTA decrypts and checks its own) |
| **(c) The ntfy app subscribed to a topic** (ntfy.sh topics go through Firebase in the Play build: "The ntfy Android app uses Firebase only for the main host ntfy.sh, and only in the Google Play flavor") | the ntfy app, which shows the text itself | subscribe in ntfy to a topic (an `ntfy://` link can do it: "Subscribes to the topic if not already subscribed") | none extra on ntfy.sh with Firebase | Plain: ntfy has no end-to-end encryption, and Google carries it |

(c) shows a topic or a link to the person, and puts plain text through ntfy.sh and Google, so it is out. (a) is UnifiedPush's purpose. (b) needs no other app, at the price of a permanent notification from VESTA. Recommended: **(a), with (b) offered when no push app is installed** ([decision 2](#7-decisions-for-the-owner)).

**Opening VESTA from the notification:** VESTA's app posts the notification itself, so tapping it opens VESTA directly, on the notices.

### iOS
- **Only ntfy's own iOS app can receive ntfy's pushes.** Apple: a device token is "unique to both the device and your app", and "You can't use the same device token for more than one app, even when the apps are on the same device". The sender needs the app's team signing key, and `apns-topic` "is your app's bundle ID". ntfy's iOS app receives through Firebase Messaging over APNs (`SubscriptionManager.swift`: `Messaging.messaging().subscribe(toTopic:)`). VESTA's app cannot receive those.
- **ntfy's iOS app subscribes by hand.** Its "add subscription" screen asks for a topic name, and for a self-hosted server its URL (`SubscriptionAddView.swift`). Its `Info.plist` declares no URL scheme, so no link can subscribe it, and nothing else can subscribe for the person. The person would see and type a topic: against the glossary and against "by itself".
- **A self-hosted server reaches iPhones only through ntfy.sh.** ntfy: "iOS heavily restricts background processing, which sadly makes it impossible to implement instant push notifications without a central server". A self-hosted server sets `upstream-base-url`. Then, for every message, it sends ntfy.sh a `POST` to `<upstream>/<sha256 of the topic URL>` with an empty body and `X-Poll-ID: <message id>`. It sends it once, with a 10-second timeout and no retry (`server.go`, `forwardPollRequest`). ntfy.sh pushes "New message" to the iPhone. ntfy's notification extension then fetches the message from the self-hosted server (`/<topic>/json?poll=1&id=<id>`) and shows it; if that fails, it shows "New message" (`NotificationService.swift`). Without `upstream-base-url`, "delivery can take hours" (config docs). So even a household's own server depends on ntfy.sh for iPhones, and ntfy.sh learns the hashed topic and the timing.
- **VESTA's app cannot poll instead.** Background refresh runs when iOS decides. ntfy's own experience: "iOS 'intelligently' decides when to run background tasks, NOT when you schedule / request them". A refresh asked every 15 minutes "was executed only once in the day" (`docs/TECHNICAL_LIMITATIONS.md`, ntfy-ios).
- **What would "just work":** a push relay run by the project, holding the project's APNs key (never in this repository). Hubs hand it a per-phone token and an encrypted payload. VESTA's notification service extension decrypts it on the phone. Apple: a service extension can "Decrypt data sent in an encrypted format" when the payload has `mutable-content` 1, within "about 30 seconds". That is the roadmap's "APNs relay", now with a reason. It is decision 1(c), designed in [`project-server.md`](project-server.md).

### In one line each
- **Android:** just works once ntfy is installed (or with VESTA's own connection), encrypted, with a permanent notification from whichever app holds the connection.
- **iOS:** does not work through ntfy without the person typing a topic into another app; it needs the project's own relay.

## 4. The home's side

### Sending
- **What sends:** a new part of the hub, `notify`, listens to the same events that make notices and alerts. For each admin phone with notifications on, for that home:
  - it checks the registration and the phone's role again;
  - it pads, signs and encrypts the payload;
  - it `POST`s it to the phone's address with `Content-Encoding: aes128gcm`.
- **A closed list, like the charger's cloud:** one request, `POST` to a registered address, and nothing else. It follows no redirects. A test checks every outgoing request.
- **Addresses are checked strictly when a phone registers.** Anything else is refused there, before anything is sent. An address must be exactly:
  - `https://<the home's push server host>/up<12 letters or digits>?up=1`;
  - with no port other than the server's;
  - with no user part and no fragment;
  - at most 1000 bytes.

  The topic's form is the ntfy app's today, kept in one place so it can change with ntfy.
- **Why the check is strict.** With only the host checked, the path and query would be the phone's choice. ntfy reads publish options from the query string as well as headers (`readParam`, `server.go`). A phone, or a stolen one, could then make the home:
  - send e-mails (`email=`), switch off the cache (`cache=no`), delay a message, or attach anything;
  - leave UnifiedPush mode (`poll-id=`, `parsePublishParams`);
  - with a household's own server and its token, publish to that household's other topics;
  - with no host check at all, send requests into the home network's own devices (server-side request forgery).

  A household's own server is set by an admin, never by a phone ([decision 5](#7-decisions-for-the-owner)).
- **One registration per phone per home.** It is keyed by the phone's id, and an address another phone already holds is refused. The keys are checked when the phone registers: a valid P-256 public key, a 16-byte auth secret.
- **Kept where secrets are kept:**
  - The registrations (address, public key, auth secret) and the home's push key live in the home's folder (`push.json`, `push.key`, `0600`).
  - They are never in an API answer, a log or an error, and a test checks this, as for the charger's key.
  - They are left out of any backup of the home's keys, and a phone registers again after a restore.
  - On the phone, the UnifiedPush connector's preferences are left out of Android's backup (`dataExtractionRules`), as the home keys are.

### When the home has no internet
- **Rule 7 first:** the doorbell's own chime rings, and the panel shows the ring. Neither depends on this.
- **Notices are kept anyway** (`notices.json`); the notification is only a pointer to them.
- **Each kind has a life:**

  | Kind | Life |
  |---|---|
  | Doorbell | 2 minutes |
  | Admin notices | 24 hours |

  A message past its life is never sent. A doorbell from an hour ago is noise, and an addition is still worth knowing when the internet comes back. The queue is not kept across a restart: at start it is rebuilt from the unseen notices still within their life.
- **Retries:** after a network error or a `5xx` other than `507`, after 5 s, 30 s, 2 min, 10 min, then every 30 min, within the kind's life.
- **What ntfy answers, and what the home does** (ntfy never answers `404` for an unknown topic; `server.go`, release notes v2.37.0):

  | Answer | Meaning | The home |
  |---|---|---|
  | `507` | No subscriber has been seen on that topic lately (the phone's ntfy app is not connected) | Tries again within the life |
  | `410` | The topic is abandoned: no subscriber for 4 days | Marks the registration dead, and the phone registers again the next time it connects |
  | `429` | That registration's limit | Waits as long as `Retry-After` says, or an hour if it says nothing, for that registration only. Only after `429` on two or more registrations does the home wait for the whole server: one person with one phone's topic must not silence every phone. |
  | Any other `4xx` | Not going to succeed | Marks the registration dead, logged without the address |
- **Collapsing:** several notices for one phone while it waits become one "Several things happened" message. A doorbell is never collapsed into something else.

### Rate limits
- **On ntfy.sh, UnifiedPush messages are counted against the phone, not the home.** ntfy.sh runs `visitor-subscriber-rate-limiting`. Release notes v2.37.1 mention "on ntfy.sh, v2.37.0's writes of ~45k topics" with that setting. With it, UnifiedPush messages "are counted against the subscriber's account only while it has a tier, and against the subscriber's IP address otherwise" (release notes v2.37.0).
- **The limits themselves:** each "visitor" is identified by IP (IPv4 /32 and IPv6 /64 by default, config docs). "On ntfy.sh, the daily message limit is 250"; by default, a burst of 60 requests, then "one request per 5 seconds" (publish docs, "Limitations").
- **What that means:**
  - **A phone on mobile data** shares its carrier's public IPv4 address with strangers, and with its own other apps that use ntfy. Their messages count against the same 250.
  - **Someone with one phone's topic** can use that phone's allowance by publishing to it. They can perhaps also become the subscriber that is billed: ntfy's docs say the first subscriber, and the review read the code as the latest. That is not settled here, and the home assumes they can.
  - Either way it reaches one phone, and the home's per-registration `429` keeps the other phones notified.
- **The home limits itself** well under that, whoever pays:
  - **Per phone:** at most one message per 30 s, and later ones are collapsed.
  - **Per home:** at most 100 a day; the rest wait in the notices.
  - **Doorbell:** at most one ring per 30 s per phone (a finger held on the button).
- **A household's own server** removes shared limits. So might an ntfy.sh account: paid plans are "for people that do not want to self-host, and/or need higher limits" (FAQ), with no numbers given there.

## 5. The default service and a household's own
The same shape as [`away-from-home.md`](away-from-home.md), decision 5:
- **One place for the default:** `notify::default_server()`, ntfy.sh today. ntfy says: "I will always allow usage of the ntfy.sh server without signup and free of charge" (FAQ). It publishes the limits above and no uptime guarantee.
- **A household's own ntfy server is a setting:** an admin, at the panel, with the settings PIN. It replaces the default rather than adding to it.
  - **The home's access token** is optional, for the home's publishing. It belongs to a user of its own that can only write to `up*`, and is kept in the home's folder like any device secret, never shown again.
  - **Changing the server is announced.** The notice "Notifications from {{home}} will now come another way" goes to every admin through the old server before the switch. Then every registration is dropped, and each phone registers again on its next connection.
  - **What changes for Android:** the phone's ntfy app must use the same server. UnifiedPush registers with the push app's server, so a phone whose ntfy app points elsewhere is refused ([section 4](#sending)) and told so. A protected server needs a user and password typed into the ntfy app ([section 2](#the-address-one-per-phone-per-home)). That is the one place a household with its own server sees anything about it, and it needs words when chosen.
  - **What it gives back:** a server reachable at the home sees the phones only as the home sees them. A server on the home network still delivers to phones at home when the internet is down.
  - **What changes for iOS:** nothing until decision 1(c). Even then, an own ntfy server would not reach iPhones without ntfy.sh ([section 3](#ios)).
- **A project-run push server** is now designed ([`project-server.md`](project-server.md)): the default moves in one place, to the project's service, and ntfy.sh stays the default for Android phones without Google's services.
- **No test, example or development run contacts a real push server by default.** As with `VESTA_RELAYS`, a developer turns it on deliberately (`VESTA_PUSH=default` or `VESTA_PUSH=https://ntfy.example`). Tests run a pretend push server on loopback.

## 6. Threat model
| Attacker | Wants to | What stops them | What is left |
|---|---|---|---|
| Anyone on the internet | Read a home's notifications | Topics are per phone and random (about 71 bits). ntfy.sh rate-limits guessing ("you'll get quickly rate limited", FAQ). The content is encrypted for one phone. | Nothing they can read. |
| Someone with one phone's topic (from the phone, ntfy's export file, or the home's folder) | Read | Encryption | When that phone is notified, including the last 12 hours from ntfy's cache |
| The same person | Make the phone show something | VESTA shows only what it decrypted, with the home's signature, for the home of that registration, never twice. A plain payload is dropped, though the connector passes it on ([section 2](#what-is-in-a-message)). | Waking the phone's apps, battery |
| The same person | Use up the phone's allowance on ntfy.sh, or silence the home | The home waits per registration on `429` ([section 4](#when-the-home-has-no-internet)) | That one phone's notifications, while they keep it up |
| Someone with `push.json` or a phone's connector preferences (a backup, a stolen hub folder) | Forge notifications ("A phone was added", a doorbell) to train admins to ignore them | The home's signature: `push.key` is a separate key, also kept `0600`. The connector's preferences are out of Android's backup. A cap on how many notifications a phone shows per home per minute. | With the whole hub folder they hold the home itself, which is worse. |
| The same person | Replay a real message they captured | The notice id is shown once. A doorbell older than 2 minutes is dropped. | — |
| The push server's operator (ntfy.sh, or whoever runs it) | Learn about the home | Encryption, padding to one size, one priority | Timing; when each person is at home; IPs of the home and its phones; which homes share a phone; how many phones and which are admins'. A household's own server, reachable at the home, removes this for that home. |
| The same operator | Withhold or delay | Nothing: a notification can always be lost | The notices are on the home, seen when VESTA opens. Rule 7: nothing essential depends on it. |
| A removed or demoted phone, or a guest whose time ended | Keep learning | The home deletes its registrations at once. Every send checks the registration and the role again. | — |
| A copy of an admin's key | Act without that admin knowing | Every admin phone is told, the acting one included. A first use from away is never hidden. | — |
| A phone, or a stolen admin phone | Make the home send requests elsewhere, change ntfy's options, or take another phone's address | The strict address check, one registration per phone, no redirects ([section 4](#sending)) | — |
| Someone at the panel without the PIN | Switch notifications off for others, or change the server | The switch is per phone, on that phone. The server is an admin setting behind the PIN, and changing it is announced. | — |
| Someone near the phone | Read the lock screen | The fixed sentence, unless the person's setting shows private content | The kind and the home's name, with that setting |

## 7. Decisions for the owner
In the order they block the work. Each has a recommendation and its cost.

1. **iPhones.** **Revised 2026-12-01: (c) is recommended now**, by the owner's direction ("a small server [...] for notifications"): iPhones and Android phones through the same server, designed in [`project-server.md`](project-server.md). The costs below stand; that document answers them (its section 3 and decisions D3, D5, D11).
   - (a) **No notifications on iPhones until the project runs its own push relay.** iPhones see the notices in VESTA when it opens, as today. Recommended until 2026-12-01. Cost: an iPhone household gets no notifications in v1.1. The owner's own iPhone is one of them.
   - (b) **ntfy's iOS app with a topic shown once.** VESTA would show "Copy" and the person would paste it into ntfy. Cost:
     - it breaks the glossary and "by itself";
     - ntfy shows the text itself, so only the fixed sentence is safe;
     - anyone who learns the topic can make the phone show any sentence and any link (phishing);
     - Firebase and APNs carry it.

     Not recommended.
   - (c) **Build the project's push relay now** (APNs, and FCM too, so Android needs no ntfy app). This is the only way an iPhone "just works". Cost:
     - an Apple developer account and key held by the project;
     - a service the project runs and pays for, with uptime and abuse handling;
     - a privacy policy;
     - the same dependency question as the relay;
     - an APNs or FCM token is per app per device, not per home, so the project's relay, Apple and Google could link homes that share a phone;
     - FCM puts Google back on the Android path.

     **Recommended now** ([`project-server.md`](project-server.md)): the project's service, with FCM for Android phones that have Google's services.
2. **Android, how the phone receives.** **Revised 2026-12-01:** an Android phone with Google's services receives through the project's service and FCM, as a data message that VESTA opens itself ([`project-server.md`](project-server.md), section 1.1), and needs no other app. The choice below is now **only for Android phones without Google's services**, where FCM cannot run.
   - (a) UnifiedPush through the ntfy app. Cost:
     - the person installs ntfy once, and ntfy shows its permanent notification;
     - the push server sees the phone's IP address all day, so when the person is at home;
     - one connection carries every home's topics, and those of the phone's other apps that use ntfy, so homes sharing a phone are linked there.
   - (b) VESTA keeps its own connection, one per home. Cost: VESTA shows a permanent notification of its own. The push server sees the phone's IP address all day, as in (a), but VESTA's connections do not show homes together.
   - (c) **Both: (a) when a push app is installed, and otherwise offer (b) with a switch** ("Get notifications without another app: VESTA stays connected and shows a small notification all the time"). Recommended, for phones without Google's services. Cost: two ways to build and test.
3. **The default server: ntfy.sh, in one place, with a household's own ntfy server as a setting.** Recommended, the same shape as the relay. **Revised 2026-12-01:** ntfy.sh is now the open service only for Android phones without Google's services; for every other phone the default is the project's service ([`project-server.md`](project-server.md), D3 and D12). Cost, for those phones:
   - ntfy.sh sees timing, IPs, when each person is at home, and which homes share a phone;
   - each phone's 250 messages a day are shared with strangers on the same mobile IPv4 address, and with its other apps that use ntfy;
   - no guarantee of service.
4. **What a notification says: a sentence by kind with the home's name, no person's name** ([section 1](#the-words)). Recommended; possible because the content is encrypted. Cost: the lock screen shows the kind to whoever is near. The alternative is the fixed "Something happened at {{home}}. Open VESTA to see it." / "Ha pasado algo en {{home}}. Abre VESTA para verlo.", at the cost of not knowing a doorbell from a new phone.
5. **Which addresses the home accepts: exactly the ntfy app's form on the home's push server** ([section 4](#sending)). Recommended. Cost: a phone whose ntfy app uses another server gets no notifications from this home until an admin sets that server. If ntfy changes its topic's form, the check changes with it (one place).
6. **On by default for admin phones**, with the switch per phone. The system permission is asked when the phone registers, while VESTA is open. Recommended. Cost: an admin who never wanted them must switch them off.

Decided here (say if not):
- one address per phone per home, refreshed on every connection;
- the kinds and lives in [section 4](#when-the-home-has-no-internet);
- the self-imposed limits;
- every admin phone told, the acting one included;
- the home's signature on every payload;
- padding to 512 bytes.

## 8. The implementation plan
Small pull requests, each with its tests and no request to a real push server.
1. **The sender in `vesta-hub` (`notify`)**:
   - registrations in `push.json` and the home's push key in `push.key`, both `0600`;
   - padding, the Ed25519 signature with its own label, and RFC 8291 encryption (a maintained crate chosen in the pull request, or `ring`'s primitives, already in the workspace through rustls; never hand-rolled);
   - the closed list with no redirects, lives, retries per registration, collapsing and limits;
   - the strict address check;
   - the queue rebuilt at start from unseen notices.

   Tests against a pretend push server on loopback:
   - every kind;
   - the encryption against RFC 8291's worked example;
   - the signature;
   - one size for every kind;
   - the limits;
   - `507`, `410`, `429` with and without `Retry-After`, on one registration and on several;
   - no internet;
   - every address the check must refuse;
   - no secret in any answer, log or error.
2. **Registration over the link.**
   - A request from the phone, one per home, sent on every connection, carrying the address, its keys and whether the phone can show notifications.
   - The home checks it by role and by address, refuses an address another phone holds, and gives back the home's push public key.
   - Registrations go with the phone's removal, a role change or a guest's end; a dropped server; the per-phone switch.
   - Tests in `vesta-link` and `vesta-hub` style.
3. **The events.**
   - Notices and alerts (`PairingAlertKind`), removals, role changes and the away switch call `notify` for every admin phone.
   - The setting for a household's own server (panel, PIN), announced through the old server before it changes.
   - `VESTA_PUSH` for developers.
4. **Android: UnifiedPush in the phone plugin** (Kotlin, `apps/tauri/plugins/phone`):
   - registration per home at every start, and on the connector's new or dropped address;
   - the checks before showing anything: decrypted (drop when `decrypted` is false), signature, home, notice id seen once, a doorbell's age, a cap per home per minute. Tests show that a plain payload, a payload with no signature or another home's, and a replay never show anything.
   - posting the notification with the words of [section 1](#the-words), private on the lock screen, and opening the notices on tap;
   - the system permission asked at registration, and the block state reported to the home;
   - the connector's preferences out of Android's backup;
   - the "install ntfy" sentence;
   - then (b) of decision 2, if chosen.
5. **The phone's settings screen** and the iPhone sentence; the words in both languages; docs.
6. **The real test, by the owner:** an Android phone with ntfy, on mobile data, and the home on a Mac with `VESTA_PUSH=default`. Measure:
   - the time from event to notification;
   - what shows on the lock screen;
   - what happens with the phone off for an hour, and after ntfy is reinstalled;
   - the ntfy app's permanent notification and battery over a day.

**Later, each with its own design:** the project's push relay (decision 1(c), now [`project-server.md`](project-server.md), whose plan builds on step 1 here), and the doorbell's notification (v2).

## Adversarial review
A separate reviewer attacked the first draft: read someone else's notifications, learn about a home from them, spam a home's phones, abuse the registration, and check the claims against ntfy's, UnifiedPush's and Apple's own documentation and source. It read the ntfy server, ntfy-android, the UnifiedPush Android connector and ntfy-ios, and sent nothing to any push service.

**What was checked and changed.**
- I checked the findings that change facts against the source myself (Sources): one connection per server, the connector passing plain text on, the topic's form, `507` and `410`, and subscriber rate limiting on ntfy.sh.
- Everything was **fixed in this design**, except finding 4's question of which subscriber is billed, which is recorded, and the Android behaviour in finding 10, which is cited from the review's reading.

| # | Severity | Finding | Outcome |
|---|---|---|---|
| 1 | High | The draft said a push server cannot link homes that share a phone. The ntfy app keeps "one connection per base URL" for all topics (`SubscriberService.kt`), so ntfy.sh sees every home's topics, and the phone's other apps' topics, together. | **Fixed.** The claim is gone. The linking is stated in section 2, in the parties table and in the costs of decisions 2 and 3. VESTA's own connection (2(b)) is one per home. |
| 2 | High | The UnifiedPush connector passes a message it cannot decrypt on as plain text (`PushMessage(message, false)`). Anyone with the topic could have VESTA show a forged notification. | **Fixed.** Drop when `decrypted` is false, as a rule with a test (section 2, plan step 4). |
| 3 | Medium | RFC 8291 encryption does not authenticate the sender. Whoever holds `push.json` or the phone's connector preferences could forge valid notifications. | **Fixed.** The payload is signed with the home's own push key (`push.key`, Ed25519, its own label). The phone checks the signature and the home. A cap per home per minute. The connector's preferences are out of backups, and `push.json` is out of any key backup. |
| 4 | Medium | ntfy.sh bills UnifiedPush messages to the subscriber, not to the home. "On `429`, wait for the whole server" let one topic holder silence every phone. `404` is never sent; `507` and `410` are. | **Fixed:** the rate limits rewritten (verified in release notes v2.37.0 and v2.37.1); a wait per registration with `Retry-After`; the answers table. **Recorded:** which subscriber is billed when two subscribe (the docs say the first, the reviewer read the latest); the home assumes the worst. |
| 5 | Medium | Only the host was checked. ntfy reads publish options from the query string (`email=`, `cache=`, `poll-id=`, …), and a chosen path could reach a household's other topics with the home's token. | **Fixed.** Exactly `https://<host>/up<12>?up=1`, no user part, port or fragment; no redirects; one registration per phone; keys checked; the token's user writes only to `up*`. |
| 6 | Medium | "The admin who acted is not notified" hid a key copy's actions from that very admin, and from everyone in a one-admin home. | **Fixed.** Every admin is told; the phone hides only its own known actions; a first use from away is never hidden. |
| 7 | Medium | The size of the ciphertext told the kind, and who is notified told doorbell from admin events, which topics are admins', and the household's size. DNS shows timing. | **Fixed:** padding to 512 bytes. **Recorded:** the rest is in the parties table. |
| 8 | Medium | The ntfy app's all-day connection tells the server when each person is at home. ntfy.sh keeps each topic's subscriber in its database. A topic holder can read back 12 hours of timings. | **Recorded** in section 2, the threat model and decision 3's cost; a server reachable at the home is what removes it. |
| 9 | Medium | Registering once breaks silently after a reinstall of ntfy, cleared data or a lost key: the topic still accepts messages for days. | **Fixed.** Register at every start and on the connector's changes; report on every connection; the home replaces, and drops after 30 days unrefreshed. One push server per phone is stated. |
| 10 | Medium | The Android 13 permission cannot be asked when a notification arrives, and VESTA *can* read whether its notifications are blocked. | **Fixed.** Asked at registration in the foreground; "on" only once granted; the block state reported to the home. The Android calls named are from the review's reading, to be checked when built. |
| 11 | Low | Changing the push server, and removals, role changes and the away switch, were announced to no one. | **Fixed:** added as events; a server change is announced through the old server, and registrations are dropped. |
| 12 | Low | Retries to removed or demoted phones, guests at their end, and the queue across restarts were left open. | **Fixed:** checked at every send; deleted at a guest's end; the queue rebuilt from unseen notices. |
| 13 | Low | The lock screen showed the kind and home whatever the person's setting. | **Fixed:** `VISIBILITY_PRIVATE` with the fixed sentence as the public version. |
| 14 | Low | Decision 1(c)'s costs missed that APNs and FCM tokens are per app per device (homes linked), and that FCM brings Google back. | **Fixed** in decision 1(c). |
| 15 | Low | "A household's own server can do better" was overstated: phones need read on `up*`, and the ntfy app needs a typed user and password. It missed the upside: delivery at home without the internet. | **Fixed** in sections 2 and 5. |
| 16 | Low | Items marked "not verified" could be closed. | **Fixed:** the topic's form and "always instant" from ntfy-android; subscriber rate limiting on ntfy.sh from the release notes. The iOS claims are against ntfy-ios's main branch, not necessarily the App Store build. |

The reviewer found sound:
- UnifiedPush and `aes128gcm` messages go neither to Firebase nor upstream;
- the upstream poll request as described;
- ntfy never shows a UnifiedPush message itself;
- every quoted limit and docs quote;
- the UnifiedPush spec's encryption and size rules;
- the iOS app's lack of a URL scheme and of associated domains;
- outgoing HTTPS only, per-phone topics making removal work, notices as the record, and rule 7.

## Sources: what was verified and where
Read on 2026-11-30. No request was sent to ntfy.sh or any push service from this machine; documentation and source were read on the web and through GitHub's API.
- **ntfy server configuration** (docs.ntfy.sh/config):
  - "iOS instant notifications": `upstream-base-url`, the poll request with "only the message ID (in the `X-Poll-ID` header), and the SHA256 checksum of the topic URL", and "delivery can take hours" without it.
  - Access control (`auth-default-access`, tokens `tk_`, "full access to the user account").
  - Rate limiting (visitors by IP, prefix bits; the default limits) and the message cache (`cache-duration`, 12h).
  - Firebase only for ntfy.sh in the Play build.
- **ntfy publishing** (docs.ntfy.sh/publish):
  - "the topic is essentially a password";
  - "Limitations": 4,096 bytes, 250 messages a day on ntfy.sh, 60 requests then one per 5 seconds, 30 connections;
  - `X-Cache`, `X-Firebase`, `X-UnifiedPush`;
  - click links to any URI another app handles;
  - authentication (Basic, Bearer, the `auth` query parameter);
  - scheduled delivery limits.
- **ntfy's phone apps** (docs.ntfy.sh/subscribe/phone): instant delivery as a foreground service with a permanent notification; Firebase only for ntfy.sh in the Play build; `ntfy://` links on Android; UnifiedPush.
- **ntfy FAQ, privacy, known issues** (docs.ntfy.sh/faq, /privacy, /known-issues):
  - the topic as password;
  - logs with topic names and IPs;
  - battery "0-1% … in 17h";
  - free use without signup;
  - paid plans for higher limits;
  - the iOS app being "bare bones";
  - `upstream-base-url` for self-hosted iPhones.
- **ntfy issue #69** (github.com/binwiederhier/ntfy/issues/69): end-to-end encryption, open, nothing shipped.
- **ntfy server source**, `server/server.go` at commit `f2a23b1d3838` (2026-11-27), read through GitHub's API:
  - `forwardPollRequest`: `POST`, empty body, `X-Poll-ID`, the optional `Authorization` from `upstream-access-token`, a 10-second timeout, no retry;
  - `upstream: !unifiedpush`;
  - `firebase = false` for UnifiedPush and `aes128gcm`.
- **ntfy iOS app source**, at commit `9f2e3a5277f3` (2026-11-29):
  - `ntfyNSE/NotificationService.swift`: `handlePollRequest`, `poll=1&id=`, the original content on failure;
  - `ntfy/Persistence/SubscriptionManager.swift`: Firebase topic subscriptions;
  - `ntfy/Views/Subscriptions/SubscriptionAddView.swift`: the topic typed by hand;
  - `ntfy/Info.plist`: no URL scheme;
  - `ntfy/App/AppDelegate.swift`: click links opened with `UIApplication.shared.open`;
  - `docs/TECHNICAL_LIMITATIONS.md`.
- **UnifiedPush** (unifiedpush.org: home, users/faq, users/distributors/ntfy, developers/intro, developers/spec/android `AND_3.1.0`):
  - Android and Linux; iOS "won't be possible";
  - registration through a distributor;
  - RFC 8291 encryption required, VAPID optional;
  - 4096-byte messages and 1000-byte endpoints;
  - "UnifiedPush requires end-to-end encryption, but some applications fake it at this moment".
- **Apple**, developer documentation read through its JSON data:
  - "Registering your app with APNs": the device token is per app and device;
  - "Sending notification requests to APNs": `apns-topic` is the bundle ID, 4 KB payloads;
  - "Establishing a token-based connection to APNs": the team's signing key;
  - "Modifying content in newly delivered notifications": decryption in a service extension, `mutable-content`, about 30 seconds.
- **ntfy's release notes** (`docs/releases.md`, ntfy main, read through GitHub's API):
  - v2.37.0: the subscriber pays for UnifiedPush messages, counted against "the subscriber's IP address" without a tier; `410` after 4 days without a subscriber; the subscriber kept in the user database;
  - v2.37.1: "on ntfy.sh, v2.37.0's writes of ~45k topics" with `visitor-subscriber-rate-limiting`.
- **ntfy server source** again (`server.go`, the same commit): `507` (`errHTTPInsufficientStorageUnifiedPush`) and `410` (`errHTTPGoneUnifiedPushTopicAbandoned`) for UnifiedPush messages without a subscriber.
- **ntfy Android app source**, at commit `63fc4c2114e1` (2026-11-15):
  - `service/SubscriberService.kt`: "one connection per base URL open (we group all topics together)";
  - `up/BroadcastReceiver.kt`: `UP_PREFIX + randomString(TOPIC_RANDOM_ID_LENGTH)` with length 12, and `instant = true, // No Firebase, always instant!`;
  - `util/Util.kt`: `randomString` from `SecureRandom` over `[A-Za-z0-9]`, and `topicUrlUp` with `?up=1`.
- **UnifiedPush Android connector**, at commit `14427332043a` (2025-07-01): `MessagingReceiver.kt`, where an undecryptable message becomes `PushMessage(message, false)`, "trying with plain text".
- **From the review's own reading, not checked again here:**
  - the billed subscriber being the latest (`topic/service.go`);
  - ntfy's export file including UnifiedPush topics (`Backuper.kt`);
  - the connector keeping the auth secret in plain preferences (`WebPushKeysEntries23.kt`);
  - Android's notification-state calls;
  - ntfy's app never showing UnifiedPush messages (`NotificationDispatcher.kt`).
- **Not verified:** ntfy.sh's own `cache-duration` for UnifiedPush topics (12 hours is the default).
