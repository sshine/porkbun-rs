#!/usr/bin/env bash
# Starts the real web service for Playwright.
#
# `just e2e` supplies DOMAIN_SERVICE_BIN, DOMAIN_SERVICE_STATIC_ROOT and
# DOMAIN_SERVICE_TLDS; the Nix check supplies the same variables from store
# paths. The defaults make a hand-run possible after `cargo build`.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/.." && pwd)"

bin="${DOMAIN_SERVICE_BIN:-$root/target/debug/domain-service}"
static="${DOMAIN_SERVICE_STATIC_ROOT:-$root/crates/domain-service-frontend/dist}"
tlds="${DOMAIN_SERVICE_TLDS:-$root/config/tlds.jsonl}"

if [[ ! -x "$bin" ]]; then
  echo "domain-service is not built at $bin; run 'just e2e' or 'cargo build -p domain-service'" >&2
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
  --tlds "$tlds" \
  --static-root "$static" \
  --log "domain_service=warn,tower_http=warn"
