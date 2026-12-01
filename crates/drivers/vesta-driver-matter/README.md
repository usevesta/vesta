# vesta-driver-matter

Matter devices, any brand: the Hub as a Matter **controller** with a fabric of its own, on
[rs-matter](https://github.com/project-chip/rs-matter) 0.5.1 (pure Rust, `rustcrypto`). The design
is [`docs/architecture/matter.md`](../../../docs/architecture/matter.md); this crate is steps 1
to 3 of its plan.

**A household's build has no Matter yet.** The wall tablet's app starts the controller only when
built with its `matter` feature, until the screens exist. With it, a device already in another app
can be added from "Connect an app" with the number that app shows.

## What it does
- **The home's fabric** (`fabric.rs`): made the first time it is needed, kept in the home's folder
  under `matter/`.
  - `fabric.json` holds what is not secret: ids, the root and intermediate certificates, the Hub's
    operational certificate, the next node id. It is written last when the fabric is made.
  - `icac.*` (signs every device's certificate), `node.*` (the Hub's operational key) and `ipk.*`
    (the identity protection key) are each sealed by a `SecretSealer`. On the Android wall tablet
    that is the Keystore (wired with step 3); elsewhere they are `0600` files (`Unsealed`), as the
    home's own key is.
  - The root's own key is dropped once the intermediate is signed: the intermediate cannot be
    rotated, and a new root would be a new fabric.
  - A fabric whose keys cannot be opened is never replaced by a new one. Keys found without their
    `fabric.json` are renamed aside (`*.orphan-<time>`), never overwritten.
  - The Hub's certificate carries the panels' CASE Authenticated Tag (`PANELS_CAT`).
- **The controller** (`controller.rs`): one per home, on a thread of its own. rs-matter runs on its
  own executor (`async-io`, `embassy-time`), and the Hub's side talks to it through a channel.
  - **The Hub's node** opens no commissioning window, has no usable passcode or attestation
    credentials, announces nothing (no mDNS responder), and its access list is empty: no node, the
    Hub's own included, may read or change anything on it.
  - **One UDP socket**, dual-stack on every interface (loopback in tests). Only datagrams from the
    home network's addresses (loopback, link-local, IPv6 unique local, private IPv4) or from a
    device's known address reach the stack; the rest are dropped unread.
  - **Requests run concurrently:** command, subscribe, describe and `RemoveFabric` (with the index
    the device itself reports for VESTA's fabric, read over the same session, so no other app's
    fabric can be removed by mistake).
  - **Subscription reports** arrive through rs-matter's report handler and are routed to the
    driver that subscribed, by the node id CASE authenticated. Only the latest value of each
    subscribed attribute waits for the driver, at most one report a second is asked for, and a
    device may make its maximum interval at most an hour (Matter's own limit).
  - **Started again** with a growing delay (1 s to 2 min) if the stack stops by itself; requests
    caught in a restart are retried by the driver.
  - **Finding a device:** the stack asks where a node is, and the controller answers with the
    address the driver knows (its config, or where it was added) and, with
    `ControllerOptions::home_network`, the address the device answers at on the home network.
- **Adding a device** (`commission.rs`, `attest.rs`): VESTA's own first phase of commissioning, on
  rs-matter's public API, then rs-matter's second phase over CASE.
  1. PASE with the passcode. The PBKDF iteration count the device sends is bounded to the spec's
     1,000 to 100,000 by a patched copy of `rs-matter-sc` (`vendor/rs-matter-sc`), so a host
     answering in a device's place cannot hold the controller's thread.
  2. The device's `VendorID` and `ProductID`, then `ArmFailSafe` (90 s).
  3. **Is it genuine?** Decided before anything is installed or sent:
     - the nonce;
     - the attestation signature over the session's challenge;
     - the chain DAC → PAI → one of the makers' roots shipped with the app (signatures, names, key
       ids, constraints, key usage, dates);
     - the vendor and product ids along the chain (as attributes, or the older `Mvid:`/`Mpid:` in
       the common name);
     - the CSA-signed certification declaration, matching the device's own ids;
     - the CSA's test vendors and test keys refused.

     Revocation is not checked yet.
  4. A device that is not verified is refused, or the household is asked (`Unverified::Ask`, a
     minute, no answer is no). One added anyway is marked for good. Never asked: a wrong clock
     (fix the time), and a lock or closure (refused, from the device types it gives over PASE).
     Each half of the first phase has 30 s; whatever ends it disarms the fail-safe.
  5. Its CSR, signed by the attested key, and its certificate from the home's intermediate.
  6. The home's root, then its certificate, naming **the panels' CASE Authenticated Tag** as its
     administrator.
  7. CASE and `CommissioningComplete`. Anything that fails before then disarms the fail-safe: the
     device rolls back.

  The roots are `paa/production-roots.pem`: 73 PAAs from the CHIP SDK's mirror of the CSA's ledger,
  taken at the commit in `paa/SOURCE.md` and refreshed at release by `paa/refresh.sh`. Nothing is
  asked of the ledger at run time.
- **"It's already in another app"** (`provider.rs`, `SharedDevices`): the way in for a device shared
  from another app with its 11-digit number, the contract's `shared` way (at home only, on the
  panel or a phone).
  1. The number is asked for; its check digit catches a typo before anything is sent.
  2. The home network is listened to for the whole window (`discover.rs`, `_matterc._udp` with the
     number's short discriminator): home addresses only, two per device, sixteen in all.
  3. Each device that answers is tried until one takes the number, then checked and added as
     above. "Wrong number" only when a device answered and none took it; five end the session.
  4. The device is listed with its maker's product name (cleaned) and handed to the Hub, `verified`
     kept in its entry.

  What ends it is an `AddProblem` with the panel's words (device full, already set up, can't
  verify, failed the check, a lock not verified, the clock wrong, refused by the device, not
  supported). A flow that ends before its device was saved, a failed save included, takes VESTA
  off it again (`cancel`). What the contract leaves for later is listed in `matter.md`, step 3.
- **Finding a device again** (`discover.rs`): the controller hands the stack the address it knows,
  and looks the device up on the home network too (`_matter._tcp`, its operational name). The
  address that answers is used from then on. Only a candidate: CASE decides.
- **A device** (`device.rs`): a `DeviceDriver` built from its entry in `config.json` (`config.rs`:
  node id, the fabric index the device gave VESTA, whether it was verified, its last address and
  its endpoints; no secret).
  - It subscribes to what it maps and publishes each report as the capability's state.
  - A device silent for longer than the subscription's maximum interval counts as offline, and is
    subscribed to again with backoff.
  - Commands are Matter invokes, confirmed by the reports that follow.
  - **Unverified** (`DeviceDriver::unverified`): never a door, gate, garage door or lock. Its entry is
    refused with such a type, and the Hub reverts any such type from the config.
- **The mapping** (`mapping.rs`, `matter.md` section 8):

  | Matter | VESTA |
  |---|---|
  | On/Off `OnOff`; `On`, `Off`, `Toggle` | `on_off` |
  | Level Control `CurrentLevel` (1–254); `MoveToLevelWithOnOff` | `level` (percent; at least 1 % when above zero) |
  | Color Control (feature `CT`) `ColorTemperatureMireds`, `ColorTempPhysicalMin/MaxMireds`; `MoveToColorTemperature` | `color_temperature` (Kelvin = 1 000 000 / mireds; the range from the physical limits) |
  | Light device types (`0x0100`, `0x0101`, `0x010C`, `0x010D`) | `light` |
  | Plug-in units (`0x010A`, `0x010B`) | `outlet` |
  | Other endpoints with On/Off | `switch` |

  A device with one mapped endpoint gets `main`; one with several gets `ep<N>`.

## Tests
- Unit tests: the conversions, the device entry, the endpoints from a descriptor, the fabric made
  once and kept, sealed keys never in the clear and never replaced.
- Attestation (`attest.rs`): rs-matter's test device credentials, signed as the device signs them.
  - Verified with the CHIP SDK's test root under the test policy.
  - Test material refused under the real policy, even with its root; not recognised against the
    shipped roots.
  - A tampered signature, a replayed challenge, a wrong nonce, the intermediate in the device's
    place, a wrong clock, broken elements and a wrong CSR signature: each fails.
  - Every shipped root loads.
  - A pretend device asking PASE for 4 billion PBKDF iterations is refused at once, and the same
    answer with 1,000 is taken (`tests/virtual_light.rs`).
  - Ids in both forms (a CHIP SDK test DAC of the older form).
- `tests/virtual_light.rs` (feature `test-support`, loopback only, no mDNS) uses a virtual
  white-tone light: rs-matter's own On/Off, Level Control and Color Control handlers
  (`tests/support/light.rs`), and rs-matter's test attestation credentials. The test:
  1. tries to add it against the shipped roots: not recognised, refused, nothing left on it. The
     household asked, answering no: the same. Another light, the household answering yes: added,
     marked unverified;
  2. adds it, verified against the CHIP SDK's test root (`src/testing/data`), with the panels'
     tag, not the Hub's node id, as its administrator;
  3. reads its descriptor into a device entry;
  4. switches, dims and tones it through the `DeviceDriver`, each state coming back through the
     subscription;
  5. restarts the controller from the same folder (the same fabric reaches the same light);
  6. takes VESTA off the light with `RemoveFabric`.

  A second test drives "It's already in another app" without the Hub: a well-formed wrong number
  is refused by the light and asked again; the right one lists it; leaving releases it. The same
  way in, through the Hub's API and then switched over the WebSocket, is
  `crates/vesta-drivers/tests/matter_hub.rs`.
- The virtual light and the test root are in `src/testing` (feature `test-support`), so the
  composition root's tests use them too.

## Sources
| Statement | Where |
|---|---|
| Commissioner, IM client, report handler, fabric API | rs-matter 0.5.1: `rs-matter-onboard/src/lib.rs`, `rs-matter-im-core/src/client.rs`, `rs-matter-im/src/report.rs` (`ReportDataHandler`, `InteractionModel::new_with_reports`), `rs-matter-node-core/src/fabric.rs` |
| Cluster, attribute and device type ids | the Matter 1.6.1 data model in the CHIP SDK (`data_model/1.6.1`), and rs-matter's generated clients (`rs-matter-dm-clusters`) |
| A subscription's later reports arrive on exchanges the device opens | `rs-matter-transport/src/proto/im.rs` (`SubscribePrimingChunk::complete`) |
| The attestation and CSR signatures, the elements' and NOCSR's tags, the CAT subject form, the PBKDF bounds | Matter Core (the checks as `matter.md` section 7 lists them), and how the CHIP SDK and rs-matter's own device side build them (`rs-matter-node-core`, `credentials/test/attestation`) |
| The roots | `paa/SOURCE.md` |

## Not verified
These need real devices or later steps:
- A real device, a real home network, IPv4-only devices through the dual-stack socket, and how
  long real devices make the subscription's maximum interval.
- The restart after the stack stops by itself is not exercised by a test (nothing here makes the
  stack fail), nor is the empty access list (the light never reads from the Hub).
- Home networks on addresses that are public (a few ISPs and offices number their LAN from
  public ranges): their devices reach the stack only once their address is known.
- mDNS on a real home network: discovery is tested with known addresses only (no test talks to
  the network). Devices whose address changes are looked up, untested.
- A device the Hub crashed on while it was listed keeps VESTA until removed in the other app (see
  `matter.md`, step 3).
- A real device's attestation: only rs-matter's test credentials and one CHIP SDK test certificate
  went through the check. Revocation is not checked.
- Expired certificates fail closed; whether the CHIP SDK checks dates only at issuance was not
  checked.
- The Keystore sealing of the fabric's keys on Android: the adapter (`apps/tauri`,
  `hub/matter.rs`) is built and linted for Android; on the emulator, see the pull request.
