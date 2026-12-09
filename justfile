# Default recipe: list available commands
default:
    @just --list

# Format Rust, Nix, TOML, YAML, Markdown, CSS, JS and TS
fmt:
    treefmt

# Check formatting without changing files
fmt-check:
    treefmt --fail-on-change --no-cache

# Run clippy for the host workspace and the wasm crate
lint:
    cargo clippy --workspace --exclude porkbun-frontend --all-targets -- -D warnings
    cargo clippy --package porkbun-frontend --target wasm32-unknown-unknown -- -D warnings

# Run all tests that need no credentials
test:
    cargo test --workspace --exclude porkbun-frontend

# Run the read-only live tests with credentials from secretspec
live-test *args:
    secretspec run --reason "porkbun-rs live API tests" -- \
        cargo test --package porkbun-api --test live -- --ignored --nocapture {{args}}

# Configure the default SecretSpec provider once per machine
[group('secrets')]
secrets-init:
    secretspec config global init

# Prompt for both Porkbun keys and store them in the configured provider
[group('secrets')]
seed-porkbun-keys:
    #!/usr/bin/env bash
    set -euo pipefail
    reason="porkbun-rs local credentials"
    # The value is prompted for and never appears in an argument list.
    secretspec set --reason "$reason" PORKBUN_API_KEY
    secretspec set --reason "$reason" PORKBUN_SECRET_API_KEY

# Report which live-test credentials are missing from the configured provider
secrets-check:
    secretspec check --reason "porkbun-rs live API tests"

# Build the release binaries
build:
    cargo build --release --workspace --exclude porkbun-frontend

# Build the wasm frontend bundle
frontend:
    nix build .#frontend --no-link --print-out-paths

# Run the daemon with credentials from secretspec
run-daemon *args:
    secretspec run --reason "porkbun-rs daemon" -- \
        cargo run --package porkbund -- \
        --database .data/porkbun.db \
        --gtlds config/gtlds.txt \
        --bind 127.0.0.1:8080 {{args}}

# Run the web service against a local daemon and the built frontend
run-web *args:
    #!/usr/bin/env bash
    set -euo pipefail
    static=$(nix build .#frontend --no-link --print-out-paths)
    cargo run --package porkbun-web -- \
        --static-root "$static" \
        --tlds config/tlds.jsonl \
        --daemon-url http://127.0.0.1:8080 \
        --bind 127.0.0.1:8081 \
        --health-bind 127.0.0.1:9091 {{args}}

# Start the e2e web service (Playwright normally starts this itself)
serve-e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --package porkbun-web
    export PORKBUN_WEB_BIN="$PWD/target/debug/porkbun-web"
    export PORKBUN_WEB_STATIC_ROOT="$(nix build .#frontend --no-link --print-out-paths)"
    export PORKBUN_WEB_TLDS="$PWD/config/tlds.jsonl"
    exec bash e2e/serve-web.sh

# Run the Playwright e2e suite; Playwright starts the fixture daemon and web service
e2e *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --package porkbun-web
    export PORKBUN_WEB_BIN="$PWD/target/debug/porkbun-web"
    export PORKBUN_WEB_STATIC_ROOT="$(nix build .#frontend --no-link --print-out-paths)"
    export PORKBUN_WEB_TLDS="$PWD/config/tlds.jsonl"
    playwright test -c e2e/playwright.config.ts {{args}}

# Render the chart with a placeholder secret reference
chart-template:
    helm template porkbun-rs deploy/helm/porkbun-rs \
        --namespace porkbun-rs \
        --set apiKeys.existingSecret=porkbun-rs-api-keys

# Render the chart, validate it, and compare the ConfigMaps with the sources
chart-check:
    #!/usr/bin/env bash
    set -euo pipefail
    f=$(mktemp --suffix=.yaml)
    t=$(mktemp)
    p=$(mktemp)
    trap 'rm -f "$f" "$t" "$p"' EXIT
    helm template porkbun-rs deploy/helm/porkbun-rs \
        --namespace porkbun-rs \
        --set apiKeys.existingSecret=porkbun-rs-api-keys > "$f"
    yq -r 'select(.kind == "ConfigMap") | .data."gtlds.txt"' "$f" > "$t"
    diff -u config/gtlds.txt "$t"
    yq -r 'select(.kind == "ConfigMap") | .data."tlds.jsonl"' "$f" > "$p"
    diff -u config/tlds.jsonl "$p"
    kubeconform -strict -summary "$f"

# Package the chart into dist/
chart-package:
    helm package deploy/helm/porkbun-rs --destination dist

# Build the OCI image and print the script that streams it
image:
    nix build .#image --no-link --print-out-paths

# Run the same checks as CI
ci: fmt-check lint test chart-check
    @echo "All CI checks passed!"

# Run the whole Nix check suite
flake-check:
    nix flake check --print-build-logs

# Generate documentation
doc:
    cargo doc --no-deps --workspace --exclude porkbun-frontend

# Clean build artifacts
clean:
    cargo clean
