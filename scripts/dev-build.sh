#!/usr/bin/env bash
# Fast development loop: build the wasm hydration bundle incrementally and
# embed it into a dynamically linked native binary.
set -euo pipefail

root="$(git rev-parse --show-toplevel)"
cd "$root"

dist="$root/crates/dashboard/dist"

cargo build \
  -p nowplaying-dashboard \
  --lib \
  --target wasm32-unknown-unknown \
  --no-default-features \
  --features hydrate

rm -rf "$dist"
mkdir -p "$dist"
wasm-bindgen \
  --target web \
  --no-typescript \
  --out-dir "$dist" \
  --out-name dashboard \
  target/wasm32-unknown-unknown/debug/nowplaying_dashboard.wasm

NOWPLAYING_DASHBOARD_DIST="$dist" \
  cargo build -p nowplaying-dashboard --bin nowplaying-dashboard

printf 'dev binary: %s\n' "$root/target/debug/nowplaying-dashboard"
