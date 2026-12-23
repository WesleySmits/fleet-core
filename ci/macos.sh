#!/bin/sh
# What has to pass on a Mac before a change goes to main. GitHub does not run it.
set -eu
[ "$(uname)" = Darwin ] || { echo "this is for a Mac" >&2; exit 2; }
export RUSTFLAGS="-D warnings"
cargo test --locked
cargo test --locked --features crash-test
cargo test --locked --test pairing -- --ignored
# Without network and without starting any other program.
fleet=$(cargo metadata --locked --no-deps --format-version 1 |
    sed 's/.*"target_directory":"\([^"]*\)".*/\1/')/debug/fleet
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
FLEET_HOME=$state/fleet sandbox-exec -p "(version 1)(allow default)(deny network*)(deny process-exec*)(allow process-exec (literal \"$fleet\"))" "$fleet" status --refresh
