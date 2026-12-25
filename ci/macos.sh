#!/bin/sh
# What has to pass on a Mac before a change goes to main. GitHub does not run it.
set -eu
[ "$(uname)" = Darwin ] || { echo "this is for a Mac" >&2; exit 2; }
cd "$(dirname "$0")/.."
[ -z "$(git status --porcelain --untracked-files=all)" ] || {
    echo "commit your changes first: the result stands for a commit" >&2
    exit 2
}
commit=$(git rev-parse HEAD)
echo "testing $commit"
export RUSTFLAGS="-D warnings"
ci/install-test.sh
ci/quality.sh
if command -v cargo-nextest >/dev/null 2>&1; then
    # Storage and status tests keep real F_FULLFSYNC flushes and real 1s CPU sampling.
    cargo nextest run --locked --features crash-test \
        -E 'not test(/crash_test/) and (binary(store) or binary(journal) or binary(packages) or binary(status))'
    # High-level tests skip physical SSD flush barriers and 1s CPU sleeps.
    FLEET_NO_FLUSH=1 FLEET_FAST_MEASURE=1 cargo nextest run --locked --features crash-test \
        -E 'not test(/crash_test/) and not binary(store) and not binary(journal) and not binary(packages) and not binary(status)'
    # Crash-test-only tests run once without repeating the normal suite.
    # Storage crash tests keep real F_FULLFSYNC flushes; higher-level suites skip
    # physical SSD barriers (`FLEET_FAIL_AT` still fires before `skips_flushes`).
    cargo nextest run --locked --features crash-test \
        -E 'test(/crash_test/) and (binary(store) or binary(journal) or binary(packages))'
    FLEET_NO_FLUSH=1 FLEET_FAST_MEASURE=1 cargo nextest run --locked --features crash-test \
        -E 'test(/crash_test/) and not binary(store) and not binary(journal) and not binary(packages)'
    # Verify the binary built without crash-test ignores crash variables.
    cargo nextest run --locked --test store \
        -E 'test(=without_the_feature_nothing_can_kill_the_program)'
    cargo nextest run --locked --test pairing --run-ignored ignored-only
else
    cargo test --locked
    cargo test --locked --features crash-test crash_test
    cargo test --locked --test pairing -- --ignored
fi
# Without network and without starting any other program (built without crash-test).
cargo build --locked --bin fleet
fleet=$(cargo metadata --locked --no-deps --format-version 1 |
    sed 's/.*"target_directory":"\([^"]*\)".*/\1/')/debug/fleet
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
FLEET_HOME=$state/fleet sandbox-exec -p "(version 1)(allow default)(deny network*)(deny process-exec*)(allow process-exec (literal \"$fleet\"))" "$fleet" status --refresh
echo "passed on $commit"
