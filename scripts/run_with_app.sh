#!/bin/bash -e
# Runs WasabiOS in QEMU with one more app in the boot volume.
# Usage: scripts/run_with_app.sh <path to the file of the app>
WASABI_DIR="$(cd "$(dirname "${BASH_SOURCE:-$0}")/.." && pwd)"
if ! [ -f "$1" ] ; then
    echo "Usage: $0 <path to the file of the app>"
    exit 1
fi
# scripts/launch_qemu.sh copies this file next to the apps under app/.
export WITH_APP_BIN="$(readlink -f "$1")"
echo "Using wasabi at: ${WASABI_DIR}"
echo "Using app at: ${WITH_APP_BIN}"
cd "${WASABI_DIR}"
cargo run
