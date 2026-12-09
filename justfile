# Name of the application's binary.
name := 'orf'

# The location of the cargo target directory.
cargo-target-dir := env('CARGO_TARGET_DIR', 'target')

# Where soulfind is built for the e2e tests (see scripts/build-soulfind.sh).
soulfind-dir := env('SOULFIND_DIR', cargo-target-dir / 'soulfind')

# Default recipe which runs `just build-release`
default: build-release

# Runs `cargo clean`
clean:
    cargo clean

# Compiles with debug profile
build-debug *args:
    cargo build {{args}}

# Compiles with release profile
build-release *args: (build-debug '--release' args)

# Runs the unit tests (the e2e tests are ignored; see `just e2e`)
test *args:
    cargo test {{args}}

# Checks formatting, runs clippy with warnings denied (native and wasm32), and checks that orf-core and orfd have no UI in their trees
lint: fmt-check clippy wasm-clippy core-ui-free orfd-ui-free wasm-api

# Checks formatting
fmt-check:
    cargo fmt --all -- --check

# Formats the code
fmt:
    cargo fmt --all

# Runs clippy with warnings denied
clippy *args:
    cargo clippy --workspace --all-targets --locked {{args}} -- -D warnings

# Fails if orf-core depends on a UI toolkit or a GPU stack
core-ui-free:
    #!/usr/bin/env bash
    set -euo pipefail
    if cargo tree -p orf-core -e normal --prefix none --locked | grep -E '^(gpui[a-z_-]*|wgpu[a-z_-]*|winit|egui[a-z_]*|eframe) '; then
        echo "orf-core must not depend on a UI toolkit or wgpu" >&2
        exit 1
    fi

# Fails if orfd depends on a UI toolkit or a GPU stack
orfd-ui-free:
    #!/usr/bin/env bash
    set -euo pipefail
    if cargo tree -p orfd -e normal --prefix none --locked | grep -E '^(gpui[a-z_-]*|wgpu[a-z_-]*|winit|egui[a-z_]*|eframe) '; then
        echo "orfd must not depend on a UI toolkit or wgpu" >&2
        exit 1
    fi

# Checks that orf-api, with and without its HTTP/WS client, builds for the browser
wasm-api:
    cargo check --target wasm32-unknown-unknown -p orf-api --locked
    cargo check --target wasm32-unknown-unknown -p orf-api --features client --locked

# Runs clippy with warnings denied on the browser build of the UI
wasm-clippy:
    cargo clippy --target wasm32-unknown-unknown -p orf-ui -p orf-web --locked -- -D warnings

# Builds the web UI (crates/orf-web/dist), which orfd embeds the next time it is built (needs trunk)
web:
    cd crates/orf-web && CARGO_PROFILE_RELEASE_STRIP=false trunk build --release

# Serves the web UI with live reload at http://127.0.0.1:8080 (needs trunk and a running orfd that allows that origin)
web-serve:
    cd crates/orf-web && trunk serve

# Runs the daemon
daemon *args:
    cargo run --release -p orfd -- {{args}}

# Builds the container image
docker tag='orf':
    docker build -t {{tag}} .

# Checks licences, advisories, bans and sources
deny:
    cargo deny check

# Builds soulfind at the commit soulseek-rs's CI pins and prints its path (needs ldc2 and dub)
soulfind:
    scripts/build-soulfind.sh {{soulfind-dir}}

# End-to-end tests against a local soulfind and a Nicotine+ headless peer (needs ORF_E2E=1)
e2e *args:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "${ORF_E2E:-}" != "1" ]; then
        echo "the e2e tests need soulfind and Nicotine+; run them with ORF_E2E=1 just e2e" >&2
        exit 1
    fi
    SOULFIND_BIN="${SOULFIND_BIN:-$(scripts/build-soulfind.sh {{soulfind-dir}})}"
    export SOULFIND_BIN
    cargo build -p orfd --locked
    cargo test -p orf --test e2e --locked -- --ignored --test-threads=2 {{args}}

# Run the application for testing purposes
run *args:
    env RUST_BACKTRACE=full cargo run --release -p orf -- {{args}}
