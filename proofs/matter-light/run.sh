#!/bin/sh
# Builds the proof, starts the virtual light on [::1]:5540, runs the
# controller against it, and stops the light. Loopback only; no mDNS.
set -eu
cd "$(dirname "$0")"

cargo build --quiet --bins
./target/debug/virtual-light &
LIGHT=$!
trap 'kill "$LIGHT" 2>/dev/null || true' EXIT INT TERM

# Give the light a moment to bind its socket.
sleep 1
./target/debug/controller
