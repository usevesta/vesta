# Proof, not for merging: a Matter controller in Rust against a virtual light

This folder answers one question of [`docs/architecture/matter.md`](../../docs/architecture/matter.md)
(question 2, "the stack"): **can a Matter stack live inside VESTA's Hub?** It shows that
[`rs-matter`](https://github.com/project-chip/rs-matter) 0.5.1, pure Rust, can do the
controller's job from a Rust process on this Mac, and that the same code builds for the
Android wall tablet (`aarch64-linux-android`).

It is a branch and a draft pull request only. It is its own Cargo workspace, outside the
repository's members, so the repository's CI, lockfile and crates are untouched.

## What it does
Two programs:

- **`virtual-light`**: a virtual Matter on/off light (an rs-matter node: the root endpoint and
  one On/Off Light endpoint). It listens on `[::1]:5540` only and runs **no mDNS**: it announces
  nothing on any network. It opens its commissioning window with the test passcode `20202021`
  (rs-matter's test fixtures, the same as the CHIP SDK's example apps: no real device's
  secrets).
- **`controller`**: what the Hub would run. It makes a fabric of its own (a root certificate, an
  intermediate, its own operational certificate and an IPK), then **commissions the light into
  it over IP, with no Bluetooth**: PASE with the passcode, `ArmFailSafe`, `CSRRequest`,
  `AddTrustedRootCertificate`, `AddNOC`, then CASE with its operational certificate and
  `CommissioningComplete`. Then, over the CASE session, it reads `OnOff`, sends `On`, reads,
  sends `Off`, reads, and checks it read `off, on, off`.

The light's operational address is given by hand (the brief: "if discovery cannot be confined
to the machine, give the virtual device's address by hand"): when the stack asks where the
light's node is on the fabric, the controller answers `[::1]:5540` instead of browsing mDNS.
The controller refuses any address that is not loopback.

## Run it

```sh
cd proofs/matter-light
./run.sh                    # builds, starts the light, runs the controller, stops the light
```

Or by hand, in two terminals: `cargo run --bin virtual-light`, then `cargo run --bin controller`
(arguments: `[PASSCODE] [ADDR]`, default `20202021 [::1]:5540`). `RUST_LOG=debug` shows every
message.

What it printed on this Mac (2026-12-01, `RUST_LOG=info`, trimmed):

```text
controller: fabric 0x1 made, controller node 0x1b669
controller: commissioning step Pase
PASE session established: local_sessid=1, peer_sessid=1
controller: commissioning step ArmFailSafe
controller: commissioning step DeviceAttestation
controller: commissioning step CsrRequest
controller: commissioning step AddTrustedRootCertificate
controller: commissioning step AddNoc
controller: phase 1 done, the light gave our fabric its slot 1
controller: commissioning step FindOperational
controller: where is node 0x1001? answered by hand: [::1]:5540
CASE session established: local_sessid=2, peer_sessid=2
controller: commissioning step CommissioningComplete
controller: the light is commissioned into our fabric as node 0x1001
controller: read OnOff = false
controller: invoked On
controller: read OnOff = true
controller: invoked Off
controller: read OnOff = false
OnOff after commissioning: off
OnOff after On: on
OnOff after Off: off
PROOF OK: light commissioned as node 0x1001 (our fabric is slot 1 on it), switched on and off, state read back
```

and the light, at the same time:

```text
virtual light: listening on [::1]:5540 (loopback only, no mDNS); commissioning window open, passcode 20202021
Got Arm Fail Safe Request, expiry 60s
Got CSR Request
Got Add Trusted Root Cert Request
Got Add NOC Request
Added operational fabric with local index 1
Got Commissioning Complete Request
PASE Commissioning Window closed
virtual light: the lamp is now ON
virtual light: the lamp is now OFF
```

`lsof` on the light while it ran showed one socket, `UDP [::1]:5540`, and nothing else.

## For the Android wall tablet

```sh
NDK=~/Library/Android/sdk/ndk/<version>
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$NDK/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android24-clang
cargo build --release --target aarch64-linux-android
file target/aarch64-linux-android/release/controller
# ELF 64-bit LSB pie executable, ARM aarch64, ... interpreter /system/bin/linker64
```

It compiles and links with the NDK the app already uses (API 24, the app's `minSdk`). It was
not run on a device or the emulator (the emulator may run only `com.usevesta.app`).

## Measured (this Mac, 2026-12-01)

| What | Figure |
|---|---|
| rs-matter crates downloaded (20 crates, `.crate` files) | 2.8 MB |
| Crates in the proof's tree for Android (all, `env_logger` included) | 168 |
| C code compiled | none (`rustcrypto` backend; no `cc`, OpenSSL, mbedTLS or `bindgen` in the tree) |
| First debug build, everything from source | about 1.5 min |
| First release build for `aarch64-linux-android` | 50 s |
| `controller`, release, stripped: Android arm64 / macOS arm64 | 2.4 MB / 2.3 MB (this includes `env_logger` and its regex engine; what rs-matter itself adds to the app is less, not measured separately) |
| `unsafe` in the proof's own code | none (`#![forbid(unsafe_code)]`) |

## What it does not show
- **Another implementation's device.** Both ends are rs-matter. That rs-matter's commissioner
  works against the CHIP SDK's reference device is shown by rs-matter's own nightly CI
  (`chiptool-tests.yml`, suite `commissioner`, against `chip-all-clusters-app`; last nightly run
  green on 2026-12-01), not here.
- **Device attestation.** rs-matter 0.5.1's commissioner does not verify it yet; the only mode
  it offers is `allow_test_attestation: true` (accept any device). See the design, "Is the
  device genuine?".
- **Keeping the fabric.** Keys and certificates live in memory and die with the process.
- **mDNS, Thread, Bluetooth, Wi-Fi credentials, a second administrator (sharing from another
  app), subscriptions.** None is needed to answer "can the stack live in the Hub"; each is a
  step of the plan.
