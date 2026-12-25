#!/bin/sh
# Fast daily test run during development. Runs every non-crash test once;
# keeps real flushes and 1-second CPU sampling on storage and status tests,
# while skipping physical F_FULLFSYNC barriers on the remaining macOS tests.
# Run ci/macos.sh before merging to main.
set -eu
cd "$(dirname "$0")/.."
export RUSTFLAGS="${RUSTFLAGS:--D warnings}"

if command -v cargo-nextest >/dev/null 2>&1; then
    if [ "$(uname)" = Darwin ]; then
        cargo nextest run --locked --features crash-test \
            -E 'not test(/crash_test/) and (binary(store) or binary(journal) or binary(packages) or binary(status))'
        FLEET_NO_FLUSH=1 FLEET_FAST_MEASURE=1 cargo nextest run --locked --features crash-test \
            -E 'not test(/crash_test/) and not binary(store) and not binary(journal) and not binary(packages) and not binary(status)'
    else
        cargo nextest run --locked
    fi
else
    cargo test --locked
fi
