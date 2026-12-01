# vesta-driver-matter

Matter devices, any brand: the Hub as a Matter **controller** with a fabric of its own, on
[rs-matter](https://github.com/project-chip/rs-matter) 0.5.1 (pure Rust, `rustcrypto`). The design
is [`docs/architecture/matter.md`](../../../docs/architecture/matter.md); this crate is step 1 of
its plan.

**No build a household uses can add a Matter device yet.** Adding one needs the attestation check
(step 2) and the way in from the panel (step 3). Until then only tests add devices, without
checking them (the `test-support` feature, never in an app).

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
    address the driver knows (its config, or where it was added). Looking it up on the home
    network with mDNS is step 3.
- **A device** (`device.rs`): a `DeviceDriver` built from its entry in `config.json` (`config.rs`:
  node id, the fabric index the device gave VESTA, whether it was verified, its last address and
  its endpoints; no secret).
  - It subscribes to what it maps and publishes each report as the capability's state.
  - A device silent for longer than the subscription's maximum interval counts as offline, and is
    subscribed to again with backoff.
  - Commands are Matter invokes, confirmed by the reports that follow.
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
- `tests/virtual_light.rs` (feature `test-support`, loopback only, no mDNS) uses a virtual
  white-tone light: rs-matter's own On/Off, Level Control and Color Control handlers
  (`tests/support/light.rs`). The test:
  1. adds the light to the home's fabric;
  2. reads its descriptor into a device entry;
  3. switches, dims and tones it through the `DeviceDriver`, each state coming back through the
     subscription;
  4. restarts the controller from the same folder (the same fabric reaches the same light);
  5. takes VESTA off the light with `RemoveFabric`.

## Sources
| Statement | Where |
|---|---|
| Commissioner, IM client, report handler, fabric API | rs-matter 0.5.1: `rs-matter-onboard/src/lib.rs`, `rs-matter-im-core/src/client.rs`, `rs-matter-im/src/report.rs` (`ReportDataHandler`, `InteractionModel::new_with_reports`), `rs-matter-node-core/src/fabric.rs` |
| Cluster, attribute and device type ids | the Matter 1.6.1 data model in the CHIP SDK (`data_model/1.6.1`), and rs-matter's generated clients (`rs-matter-dm-clusters`) |
| A subscription's later reports arrive on exchanges the device opens | `rs-matter-transport/src/proto/im.rs` (`SubscribePrimingChunk::complete`) |

## Not verified
These need real devices or later steps:
- A real device, a real home network, IPv4-only devices through the dual-stack socket, and how
  long real devices make the subscription's maximum interval.
- The restart after the stack stops by itself is not exercised by a test (nothing here makes the
  stack fail), nor is the empty access list (the light never reads from the Hub).
- Home networks on addresses that are public (a few ISPs and offices number their LAN from
  public ranges): their devices reach the stack only once their address is known.
- Devices whose address changes: there is no mDNS lookup until step 3.
- **The devices' administrator is the Hub's node id, not the panels' tag yet.** rs-matter's
  commissioner writes `fabric.node_id()` as `CaseAdminSubject`. VESTA's own commissioning (step 2)
  writes the tag (`matter.md`, section 6). No real device is added before then.
- The Keystore sealing of the fabric's keys on Android: the seam is here; the adapter comes when
  the app starts the controller (step 3).
