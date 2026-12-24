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
cargo test --locked
cargo test --locked --features crash-test
cargo test --locked --test pairing -- --ignored
# Without network and without starting any other program.
fleet=$(cargo metadata --locked --no-deps --format-version 1 |
    sed 's/.*"target_directory":"\([^"]*\)".*/\1/')/debug/fleet
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
FLEET_HOME=$state/fleet sandbox-exec -p "(version 1)(allow default)(deny network*)(deny process-exec*)(allow process-exec (literal \"$fleet\"))" "$fleet" status --refresh
echo "passed on $commit"
