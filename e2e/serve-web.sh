#!/usr/bin/env bash
# Starts the real web service for Playwright.
#
# `just e2e` supplies PORKBUN_WEB_BIN, PORKBUN_WEB_STATIC_ROOT and
# PORKBUN_WEB_GTLDS; the Nix check supplies the same variables from store
# paths. The defaults make a hand-run possible after `cargo build`.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/.." && pwd)"

bin="${PORKBUN_WEB_BIN:-$root/target/debug/porkbun-web}"
static="${PORKBUN_WEB_STATIC_ROOT:-$root/crates/porkbun-frontend/dist}"
gtlds="${PORKBUN_WEB_GTLDS:-$root/config/gtlds.toml}"

if [[ ! -x "$bin" ]]; then
  echo "porkbun-web is not built at $bin; run 'just e2e' or 'cargo build -p porkbun-web'" >&2
  exit 1
fi
if [[ ! -d "$static" ]]; then
  echo "the frontend bundle is not built at $static; run 'just frontend'" >&2
  exit 1
fi

exec "$bin" \
  --bind 127.0.0.1:18081 \
  --health-bind 127.0.0.1:18082 \
  --daemon-url http://127.0.0.1:18080 \
  --gtlds "$gtlds" \
  --static-root "$static" \
  --log "porkbun_web=warn,tower_http=warn"
