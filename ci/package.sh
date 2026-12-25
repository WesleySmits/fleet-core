#!/usr/bin/env bash
# Builds Fleet for this computer and packs it for others.
#
# Usage: ci/package.sh FOLDER
# Makes FOLDER with fleet-<version>-<os>-<arch>.tar.gz and SHA256SUMS.
#
# The same commit gives the same bytes in any folder and for any user, as long
# as the compiler, the linker and the system libraries are the same.
set -euo pipefail
export LC_ALL=C TZ=UTC COPYFILE_DISABLE=1
unset TAR_OPTIONS GZIP
umask 022

stop() {
  echo "package: $1" >&2
  exit 1
}

[ $# -eq 1 ] || stop "usage: ci/package.sh FOLDER"
case $1 in /*) out=$1 ;; *) out=$PWD/$1 ;; esac
[ ! -e "$out" ] || stop "$1 is already there"
cd "$(dirname "$0")/.."
root=$(pwd -P)
changed=$(git status --porcelain --untracked-files=all)
[ -z "$changed" ] || stop "commit your changes first: the package stands for a commit"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
crates=${CARGO_HOME:-$HOME/.cargo}
sysroot=$(rustc --print sysroot)
system=$(rustc -vV | sed -n 's/^host: //p')
compiler=$(rustc -vV | sed -n 's/^commit-hash: //p')
library=$sysroot/lib/rustlib/src/rust/library
[ -d "$library/vendor" ] || stop "the licence texts of Rust itself are missing: rustup component add rust-src"
cargo fetch --quiet --locked --target "$system"
cargo metadata --locked --offline --format-version 1 --filter-platform "$system" >"$scratch/metadata"

licences=$scratch/THIRD-PARTY-LICENSES
# The same list for programs that look for known problems, as CycloneDX.
components=$scratch/components

# Usage: add TITLE FILE...
add() {
  printf '\n%s\n%s\n' "$(printf '=%.0s' {1..78})" "$1" >>"$licences"
  local file
  shift
  for file in "$@"; do
    [ -s "$file" ] || stop "there is no licence text at $file"
    printf '\n--- %s ---\n\n' "$(basename "$file")" >>"$licences"
    tr -d '\r' <"$file" >>"$licences"
  done
}

# Usage: add_crate NAME VERSION LICENCE FOLDER
add_crate() {
  local texts=() file complete=
  while IFS= read -r file; do
    texts+=("$file")
    # A shorter file only names the licence, or points at another file.
    [ "$(wc -c <"$file")" -lt 500 ] || complete=yes
  done < <(find "$4" -maxdepth 1 -type f \( -iname 'licen[cs]e*' -o -iname 'unlicen[cs]e*' \
    -o -iname 'copying*' -o -iname 'copyright*' -o -iname 'notice*' \) | sort)
  [ -n "$complete" ] || stop "$1 $2 has no licence text"
  add "$1 $2
Licence: $3
Source: https://crates.io/crates/$1/$2" "${texts[@]}"
  printf '%s\t%s\t%s\n' "$1" "$2" "$3" >>"$components"
}

echo "The program fleet contains the software below. Each part keeps its own licence." >"$licences"

# What is linked in: no test tools and no macros. Cargo's tree knows that, and
# its metadata knows where the sources are.
cargo tree --locked --offline --target "$system" --edges normal,no-proc-macro --prefix none \
  --no-dedupe --format '{p}' | awk '{print $1 " " substr($2, 2)}' | sort -u >"$scratch/tree"
jq -r --rawfile tree "$scratch/tree" '
  ($tree | split("\n")) as $linked | .resolve.root as $own
  | .packages | map(select(.id != $own and ("\(.name) \(.version)" | IN($linked[])))) | sort_by(.name, .version)[]
  | [.name, .version, .license // "see below", (.manifest_path | rtrimstr("/Cargo.toml"))] | @tsv
' "$scratch/metadata" >"$scratch/linked"
# The tree has one line more: Fleet itself.
[ "$(wc -l <"$scratch/tree")" -eq $(($(wc -l <"$scratch/linked") + 1)) ] || stop "a crate has no known source"
while IFS=$'\t' read -r name version licence folder; do
  add_crate "$name" "$version" "$licence" "$folder"
done <"$scratch/linked"

# The Rust standard library is linked in too, with crates of its own. Rust's
# list of licences leaves some of those out, so they come from its sources.
notices=$sysroot/share/doc/rust
sed -n '/<h2 id="in-tree-files">/,/<h2 id="out-of-tree/p' "$notices/COPYRIGHT-library.html" |
  sed -e '$d' -e 's/<[^>]*>//g' -e 's/^ *//' | grep . >"$scratch/The Rust standard library"
own=()
while IFS= read -r file; do own+=("$file"); done < <(
  find "$library" -maxdepth 3 -type f -name 'LICENSE*' -not -path "$library/vendor/*" | sort)
add "The Rust standard library $(rustc -V | cut -d' ' -f2)" "$scratch/The Rust standard library" \
  "$notices"/licenses/{MIT,Apache-2.0,LLVM-exception,Unicode-3.0}.txt "${own[@]}"
# The folder also has what only tests and macros use. The linker says what every program gets.
echo 'fn main() {}' >"$scratch/empty.rs"
linked=$(rustc --print link-args -o "$scratch/empty" "$scratch/empty.rs")
for file in "$sysroot/lib/rustlib/$system/lib/"lib*.rlib; do
  [[ $linked == *"/$(basename "$file")"* ]] || continue
  name=$(basename "$file" | sed 's/^lib//; s/-[^-]*$//; s/_/[-_]/g')
  [ -z "$(find "$library" -maxdepth 1 -name "$name")" ] || continue
  folder=$(find "$library/vendor" -maxdepth 1 -name "$name-[0-9]*")
  [ -f "$folder/Cargo.toml" ] || stop "there is no single source for $(basename "$file")"
  title=$(basename "$folder")
  name=${title%%-[0-9]*}
  add_crate "$name" "${title#"$name"-}" \
    "$(sed -n 's/^license = "\(.*\)"/\1/p' "$folder/Cargo.toml")" "$folder"
done

# Nothing from the environment, cargo's own settings or an earlier build may
# change the program, so all of them start empty.
target=$scratch/target
mkdir "$scratch/cargo"
ln -s "$crates/registry" "$scratch/cargo/registry"
flags=(
  "--remap-path-prefix=$root=/fleet"
  "--remap-path-prefix=$scratch/cargo=/cargo"
  "--remap-path-prefix=$target=/target"
  # What the compiler writes by itself when these sources are not installed.
  "--remap-path-prefix=$sysroot/lib/rustlib/src/rust=/rustc/$compiler"
)
# Apple's linker makes the ID of a program from the paths for the debugger too,
# before they are removed. So they must not be there at all.
[ "$(uname)" != Darwin ] || flags+=(-C link-arg=-Wl,-S)
cd "$scratch"
env -i PATH="$PATH" HOME="$HOME" CARGO_HOME="$scratch/cargo" RUSTUP_TOOLCHAIN="$sysroot" \
  ${RUSTUP_HOME:+RUSTUP_HOME="$RUSTUP_HOME"} \
  ${CARGO_BUILD_JOBS:+CARGO_BUILD_JOBS="$CARGO_BUILD_JOBS"} CARGO_TARGET_DIR="$target" \
  CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f' && echo "${flags[*]}")" \
  cargo build --quiet --locked --offline --release --manifest-path "$root/Cargo.toml"
cd "$root"
program=$scratch/fleet
cp "$target/release/fleet" "$program"

if [ "$(uname)" = Darwin ]; then
  needs="macOS $(otool -l "$program" | awk '$1 == "minos" {print $2}')"
else
  # With 0x02 a version is wanted but not needed: the program starts without it.
  needs="glibc $(objdump -p "$program" | awk '$2 == "0x00" && sub("^GLIBC_", "", $4) {print $4}' | sort -V | tail -1)"
fi
grep -qF "$needs or later" docs/verify.md || stop "the program needs $needs, and docs/verify.md does not say so"

user=$(id -un)
for private in "$root" "$crates" "$scratch" "$sysroot" "$HOME" /Users/ /home/; do
  ! grep -aqF -- "$private" "$program" || stop "the program contains the path $private"
done
# Every Mac has /System/Volumes, and Fleet looks there.
times() { grep -aoF -- "$1" "$program" | wc -l; }
[ "$(times /Volumes/)" -eq "$(times /System/Volumes/)" ] || stop "the program contains the path /Volumes/"
[ "$user" = root ] || ! grep -aqwF -- "$user" "$program" || stop "the program contains the name of the user"

read -r _ version _ _ platform <<<"$("$program" version)"
platform=${platform%)}
[ "$platform" != unsupported ] || stop "Fleet does not support this computer"
name=fleet-$version-$platform
mkdir "$scratch/$name"
cp "$program" LICENSE README.md "$licences" "$scratch/$name"
# Without a time or a random number, so that it is the same each time.
jq -R -n --arg version "$version" --arg rust "$(rustc -V | cut -d' ' -f2)" '
  [inputs | split("\t") | {
    type: "library", name: .[0], version: .[1], purl: "pkg:cargo/\(.[0])@\(.[1] | @uri)",
    licenses: [{expression: (.[2] | gsub("/"; " OR "))}]
  }] as $crates
  | {
    bomFormat: "CycloneDX", specVersion: "1.6", version: 1,
    metadata: {component: {
      type: "application", name: "fleet", version: $version, licenses: [{expression: "MIT"}]
    }},
    components: ($crates + [{type: "library", name: "rust-std", version: $rust}])
  }' "$components" >"$scratch/$name/sbom.cdx.json"
chmod 644 "$scratch/$name"/*
chmod 755 "$scratch/$name/fleet"
touch -t "$(git log -1 --date=format-local:%Y%m%d%H%M.%S --format=%cd)" "$scratch/$name"/*

if tar --version | grep -q bsdtar; then
  plain=(--uid 0 --gid 0 --uname '' --gname '' --no-xattrs --no-acls --no-fflags --no-mac-metadata)
else
  plain=(--owner=0 --group=0 --numeric-owner)
fi
mkdir -p "$out"
tar -C "$scratch" --format=ustar "${plain[@]}" -cf - \
  "$name"/{LICENSE,README.md,THIRD-PARTY-LICENSES,fleet,sbom.cdx.json} | gzip -9n >"$out/$name.tar.gz"
cd "$out"
shasum -a 256 "$name.tar.gz" >SHA256SUMS
echo "package: $name.tar.gz needs $needs or later"
cat SHA256SUMS
