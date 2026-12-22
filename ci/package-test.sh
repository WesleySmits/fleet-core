#!/usr/bin/env bash
# Builds the same commit in another folder with its own crates, and requires the
# same bytes. Then requires ci/package.sh to refuse what it has to refuse.
#
# Usage: ci/package-test.sh FOLDER, the one that ci/package.sh made.
set -euo pipefail
made=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."
export RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
cargo=$(command -v cargo)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

fail() {
  echo "package-test: $1" >&2
  exit 1
}

# Usage: refuse TEXT [NAME=VALUE...]
refuse() {
  local text=$1
  shift
  ! env "$@" ci/package.sh "$scratch/refused" >"$scratch/out" 2>&1 || fail "nothing was refused: $text"
  grep -q "$text" "$scratch/out" || { cat "$scratch/out" >&2; fail "refused for another reason: $text"; }
  [ ! -e "$scratch/refused" ] || fail "a refused package was left behind"
}

git clone -q "$PWD" "$scratch/another folder"
cd "$scratch/another folder"
export CARGO_HOME="$scratch/other crates" CARGO_TARGET_DIR="$scratch/other target"
# Settings of the user that would give another program, in another place.
mkdir "$CARGO_HOME"
printf '[build]\ntarget = "%s"\n[profile.release]\nopt-level = 0\n' "$(rustc -vV | sed -n 's/^host: //p')" >"$CARGO_HOME/config.toml"
(umask 077 && TZ=Asia/Tokyo RUSTFLAGS="-C opt-level=0" ci/package.sh "$scratch/again" >/dev/null)
diff -r "$made" "$scratch/again" >&2 || fail "two builds of the same commit differ"

# A cargo that forgets to hide where it builds, and is quick about it.
mkdir "$scratch/bin"
cat >"$scratch/bin/cargo" <<TEXT
#!/bin/sh
if [ "\$1" = build ]; then
  unset CARGO_ENCODED_RUSTFLAGS
  export CARGO_PROFILE_RELEASE_OPT_LEVEL=0 CARGO_PROFILE_RELEASE_LTO=off
fi
exec "$cargo" "\$@"
TEXT
chmod +x "$scratch/bin/cargo"
refuse 'the program contains the path' PATH="$scratch/bin:$PATH"

rm "$CARGO_HOME"/registry/src/*/lexopt-*/LICENSE
refuse 'lexopt .* has no licence text'
echo change >>README.md
refuse 'commit your changes first'

echo "package-test: another folder gave the same bytes; a build path, a missing licence text and an uncommitted change were refused"
