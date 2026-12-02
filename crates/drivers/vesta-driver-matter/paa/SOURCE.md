# The roots VESTA trusts (`production-roots.pem`)

The Product Attestation Authorities (PAAs) the CSA approved, as the CHIP SDK mirrors them from the
CSA's Distributed Compliance Ledger: every `.pem` of
[`credentials/production/paa-root-certs`](https://github.com/project-chip/connectedhomeip/tree/master/credentials/production/paa-root-certs),
concatenated in name order. Public certificates, Apache-2.0 like the CHIP SDK.

| | |
|---|---|
| Taken from | `project-chip/connectedhomeip`, commit `339f641f37d7db98baa5a86beb451b7f33a05f04` (2026-12-01) |
| Roots | 73 |

The app never asks the ledger at run time (`matter.md`, decision D4): this file is refreshed at
each release with `paa/refresh.sh`, and a device from a maker newer than the app's list is "not
recognised" until VESTA is updated. Each root is checked as it is loaded (a self-signed P-256 CA);
one that is not is left out and said in the log.
