#!/usr/bin/env bash
# Refuses a crate that is not listed in ci/allowed-crates.txt, does not come
# from crates.io, or has a license that is not compatible with MIT.
set -euo pipefail
cd "$(dirname "$0")/.."
licenses='^(MIT|Apache-2\.0|BSD-2-Clause|BSD-3-Clause|ISC|Zlib|0BSD|Unlicense|Unicode-3\.0|Apache-2\.0 WITH LLVM-exception)$'
refused=$(cargo metadata --locked --all-features --format-version 1 |
  jq -r --arg ok "$licenses" --rawfile allowed ci/allowed-crates.txt '
    ($allowed | split("\n") | map(select(. != "" and (startswith("#") | not)))) as $names
    | .resolve.root as $own
    | .packages[] | select(.id != $own)
    | (.license // "none") as $license
    | if (.name as $n | $names | index($n)) == null then "\(.name): not in ci/allowed-crates.txt"
      elif .source != "registry+https://github.com/rust-lang/crates.io-index" then "\(.name): not from crates.io"
      elif ($license | gsub("[()]"; "") | gsub("/"; " OR ") | split(" (OR|AND) "; "") as $parts
            # With AND in it, every part has to be fine. Stricter than needed, never looser.
            | if test(" AND ") then $parts | all(test($ok)) else $parts | any(test($ok)) end) | not
      then "\(.name): license \($license)"
      else empty end')
if [ -n "$refused" ]; then
  echo "$refused" >&2
  exit 1
fi
echo "deps: every crate is listed and has a compatible license"
