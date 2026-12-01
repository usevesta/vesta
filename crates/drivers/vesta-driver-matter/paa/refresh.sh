#!/bin/sh
# Refreshes production-roots.pem from the CHIP SDK's mirror of the CSA's
# ledger, at release time (matter.md, decision D4). Downloads only that
# folder (a sparse clone into a temporary folder), never at run time.
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git clone -q --depth 1 --filter=blob:none --sparse \
  https://github.com/project-chip/connectedhomeip.git "$tmp/chip"
git -C "$tmp/chip" sparse-checkout set credentials/production/paa-root-certs
for f in $(ls "$tmp"/chip/credentials/production/paa-root-certs/*.pem | sort); do
  cat "$f"
  [ -n "$(tail -c1 "$f")" ] && echo
done > production-roots.pem
echo "roots: $(grep -c 'BEGIN CERTIFICATE' production-roots.pem)"
# Each root's name, so the pull request shows which ones came and went.
openssl crl2pkcs7 -nocrl -certfile production-roots.pem |
  openssl pkcs7 -print_certs -noout | grep '^subject=' | sort
echo "commit: $(git -C "$tmp/chip" log -1 --format='%H %cs')"
echo "Update SOURCE.md with these."
