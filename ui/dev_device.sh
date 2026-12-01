#!/usr/bin/env bash
#
# Run the ui/ dev server against a leafkvm-server device.
#
# The app addresses the device at the vite origin (DEVICE_API === "", see
# src/ui.config.ts), so vite.config.ts proxies /api — HTTP and the /api/ws,
# /api/rt WebSocket upgrades — to LEAFKVM_SERVER.
#
# Usage:
#   ./dev_device.sh 192.168.1.50          -> http://192.168.1.50:8080
#   ./dev_device.sh 192.168.1.50:9090     -> http://192.168.1.50:9090
#   ./dev_device.sh http://localhost:8080 -> used as-is
#
# A PC build of the daemon works too:
#   cargo run -p leafkvm-server --no-default-features

set -euo pipefail

if [ -z "${1:-}" ]; then
    echo "Usage: $0 <device IP | host:port | http(s)://url>"
    exit 1
fi

target="$1"
case "$target" in
    http://* | https://*) ;;
    *:*) target="http://$target" ;;
    *) target="http://$target:80" ;;
esac

echo "┌──────────────────────────────────────┐"
echo "│     LeafKVM Development Setup        │"
echo "└──────────────────────────────────────┘"
echo "Proxying /api to leafkvm-server at: $target"

cd "$(dirname "$0")"

LEAFKVM_SERVER="$target" npx vite dev --mode=device
