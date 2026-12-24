#!/usr/bin/env bash
# Refuses code of the program that nothing uses, functions of more than 100 lines, and
# functions that are written twice. The tests may have long tables, but no more copies
# than now. Takes well under a minute after a build.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd -P)
target=${CARGO_TARGET_DIR:-$root/target}
failed=0

cargo clippy --quiet --locked --lib --bins -- -D clippy::too_many_lines || failed=1

# Rust does not say that a public part of a library is unused, and Fleet is a library
# with a small program. So this makes one program of both. Only tests use the re-exports
# that are left then.
whole=$target/quality/whole
rm -rf "$whole"
mkdir -p "$whole"
cp -R Cargo.toml Cargo.lock src benches skills "$whole/"
{
  echo '#![allow(unused_imports)]'
  echo 'extern crate self as fleet;'
  sed -nE 's/^(pub )?mod /mod /p' src/lib.rs
  cat src/main.rs
} >"$whole/src/main.rs"
rm "$whole/src/lib.rs"
CARGO_TARGET_DIR=$target/quality RUSTFLAGS="-D dead_code" \
  cargo check --quiet --locked --manifest-path "$whole/Cargo.toml" --bin fleet || failed=1
# It is a copy too, and the next check could find it.
rm -rf "$whole"

# The versions of this tool can count differently, so the limits belong to this one.
version=0.2.1
tools=$target/quality/tools
if [ "$("$tools/bin/cargo-dupes" --version 2>/dev/null | awk '{print $NF}')" != "$version" ]; then
  # A warning in there is not ours.
  RUSTFLAGS="" cargo install --quiet --locked --root "$tools" \
    --target-dir "$target/quality/build" "cargo-dupes@$version"
  rm -rf "$target/quality/build"
fi

# Usage: copies NAME [LIMIT AND FOLDER...]
copies() {
  local name=$1
  shift
  if ! "$tools/bin/cargo-dupes" dupes --min-lines 8 "$@" >"$target/quality/$name"; then
    cat "$target/quality/$name" >&2
    echo "quality: the $name has more functions that are almost the same than it may have" >&2
    failed=1
  fi
}
# The three that are alike only turn a state into words, or call the same names. If one
# goes, lower the number. Do not make it higher.
copies program --exclude tests --exclude-tests --threshold 0.9 check --max-exact 0 --max-near 3
copies tests --path tests --threshold 0.95 check --max-exact 2 --max-near 2

[ "$failed" = 0 ] || exit 1
echo "quality: no unused code, no long functions and no new copies"
