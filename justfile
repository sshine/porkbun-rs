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
    cargo clippy --workspace --exclude domain-service-frontend --all-targets -- -D warnings
    cargo clippy --package domain-service-frontend --target wasm32-unknown-unknown -- -D warnings

# Run all tests that need no credentials
test:
    cargo test --workspace --exclude domain-service-frontend

# Run the read-only live tests with credentials from secretspec
live-test *args:
    secretspec run --reason "domain-service live API tests" -- \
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
    reason="domain-service local credentials"
    # The value is prompted for and never appears in an argument list.
    secretspec set --reason "$reason" PORKBUN_API_KEY
    secretspec set --reason "$reason" PORKBUN_SECRET_API_KEY

# Report which live-test credentials are missing from the configured provider
secrets-check:
    secretspec check --reason "domain-service live API tests"

# Build the release binaries
build:
    cargo build --release --workspace --exclude domain-service-frontend

# Build the wasm frontend bundle
frontend:
    nix build .#frontend --no-link --print-out-paths

# Run the daemon with credentials from secretspec
run-daemon *args:
    secretspec run --reason "domain-service daemon" -- \
        cargo run --package domaind -- \
        --database .data/domain-service.db \
        --gtlds config/gtlds.txt \
        --bind 127.0.0.1:8080 {{args}}

# Run the web service against a local daemon and the built frontend
run-web *args:
    #!/usr/bin/env bash
    set -euo pipefail
    static=$(nix build .#frontend --no-link --print-out-paths)
    cargo run --package domain-service -- \
        --static-root "$static" \
        --tlds config/tlds.jsonl \
        --daemon-url http://127.0.0.1:8080 \
        --bind 127.0.0.1:8081 \
        --health-bind 127.0.0.1:9091 {{args}}

# Start the e2e web service (Playwright normally starts this itself)
serve-e2e:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --package domain-service
    export DOMAIN_SERVICE_BIN="$PWD/target/debug/domain-service"
    export DOMAIN_SERVICE_STATIC_ROOT="$(nix build .#frontend --no-link --print-out-paths)"
    export DOMAIN_SERVICE_TLDS="$PWD/config/tlds.jsonl"
    exec bash e2e/serve-web.sh

# Run the Playwright e2e suite; Playwright starts the fixture daemon and web service
e2e *args:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build --package domain-service
    export DOMAIN_SERVICE_BIN="$PWD/target/debug/domain-service"
    export DOMAIN_SERVICE_STATIC_ROOT="$(nix build .#frontend --no-link --print-out-paths)"
    export DOMAIN_SERVICE_TLDS="$PWD/config/tlds.jsonl"
    playwright test -c e2e/playwright.config.ts {{args}}

# Render the chart with a placeholder secret reference
chart-template:
    helm template domain-service deploy/helm/domain-service \
        --namespace domain-service \
        --set apiKeys.existingSecret=domain-service-api-keys

# Render the chart, validate it, and compare the ConfigMaps with the sources
chart-check:
    #!/usr/bin/env bash
    set -euo pipefail
    f=$(mktemp --suffix=.yaml)
    t=$(mktemp)
    p=$(mktemp)
    trap 'rm -f "$f" "$t" "$p"' EXIT
    helm template domain-service deploy/helm/domain-service \
        --namespace domain-service \
        --set apiKeys.existingSecret=domain-service-api-keys > "$f"
    yq -r 'select(.kind == "ConfigMap") | .data."gtlds.txt"' "$f" > "$t"
    diff -u config/gtlds.txt "$t"
    yq -r 'select(.kind == "ConfigMap") | .data."tlds.jsonl"' "$f" > "$p"
    diff -u config/tlds.jsonl "$p"
    kubeconform -strict -summary "$f"

# Package the chart into dist/
chart-package:
    helm package deploy/helm/domain-service --destination dist

# Build the OCI image and print the script that streams it
image:
    nix build .#image --no-link --print-out-paths

# Build and push the image to cr.shine.town as :latest, :<version>, and :<short-sha>
image-push:
    #!/usr/bin/env bash
    set -euo pipefail
    image=$(nix build .#image --no-link --print-out-paths)
    version=$(sed -n '/^\[workspace\.package\]/,/^\[/ s/^version = "\(.*\)"/\1/p' Cargo.toml)
    sha=$(git rev-parse --short HEAD 2>/dev/null || true)
    for tag in latest "$version" "$sha"; do
      [ -n "$tag" ] || continue
      echo "pushing cr.shine.town/sshine/domain-service:$tag"
      "$image" | skopeo copy --insecure-policy \
        docker-archive:/dev/stdin \
        "docker://cr.shine.town/sshine/domain-service:$tag"
    done

# Run the same checks as CI
ci: fmt-check lint test chart-check
    @echo "All CI checks passed!"

# Run the whole Nix check suite
flake-check:
    nix flake check --print-build-logs

# Generate documentation
doc:
    cargo doc --no-deps --workspace --exclude domain-service-frontend

# Clean build artifacts
clean:
    cargo clean
