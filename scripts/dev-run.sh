#!/usr/bin/env bash
# Build the development binary and run it with the usual local defaults.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
"$root/scripts/dev-build.sh"

exec env \
  NOWPLAYING_API="${NOWPLAYING_API:-http://127.0.0.1:8181}" \
  NOWPLAYING_DASHBOARD_BIND="${NOWPLAYING_DASHBOARD_BIND:-127.0.0.1:3000}" \
  "$root/target/debug/nowplaying-dashboard"
