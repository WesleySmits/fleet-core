#!/usr/bin/env bash
# Refuses private values in anything that Git would publish: every line and
# file name in the history, commits with their headers, and tags.
#
# Usage: ci/scan.sh [--words FILE]
# FILE holds extra forbidden words, one per line. Keep it outside the repository.
#
# Findings name the commit and the rule, never the matched text or file name,
# because the output of a public build is public too. This finds known patterns
# in plain text. It cannot see inside compressed files.
#
# Exit codes: 0 clean, 1 private values found, 2 the scan could not run.
set -euo pipefail
export LC_ALL=C

stop() {
  echo "scan: $1" >&2
  exit 2
}

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
found=0

if [ $# -gt 0 ]; then
  [ $# -eq 2 ] && [ "$1" = --words ] || stop "usage: ci/scan.sh [--words FILE]"
  [ -f "$2" ] || stop "the word file does not exist"
  tr -d '\r' <"$2" | sed -E 's/^[[:space:]]+|[[:space:]]+$//g' | grep . >"$scratch/words" ||
    stop "the word file is empty"
fi
# Without the full history this would report a part as if it were the whole.
[ "$(git rev-parse --is-shallow-repository)" = false ] || stop "this is a shallow clone"

# Each rule: name, forbidden pattern, and text that is removed before matching.
s='(/|\\/|%2[Ff]|\\+)'
rules=(
  "home-path	(^|[^A-Za-z0-9._-]|\\\\[nrt]|-[IL]|/mnt/[a-z]|/var|/System/Volumes/Data)$s(Users|home)$s[A-Za-z0-9._-]+|(^|[^A-Za-z0-9])-Users-[A-Za-z0-9]	$s(Users|home)$s(example|linuxbrew)"
  'volume-path	/Volumes/[A-Za-z0-9._-]+	/Volumes/Example|/System/Volumes/(Data|VM)'
  'email	[A-Za-z0-9._%+-]+(@|%40)[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}	[A-Za-z0-9._%+-]+@([A-Za-z0-9-]+\.)*example\.(com|org|net)|([0-9]+\+)?[A-Za-z0-9-]+@users\.noreply\.github\.com|noreply@(github|anthropic)\.com|git@github\.com|@[0-9]x\.[a-z]+|@[0-9]+\.service'
  'private-key	PRIVATE KEY( BLOCK)?-----|AGE-SECRET-KEY[-]1|PuTTY-User-Key[-]File	'
  'token	(^|[^A-Za-z0-9-]|\\[nrt])(gh[opsur]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,}|sk[-_][A-Za-z0-9_-]{20,}|tskey-[a-z]+-[A-Za-z0-9-]{10,}|npm_[A-Za-z0-9]{30,}|cio[A-Za-z0-9]{32}|AIza[A-Za-z0-9_-]{30,}|A[KS]IA[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|eyJ[A-Za-z0-9_-]{10,}\.eyJ)	'
  'private-address	(^|[^0-9.])(10\.[0-9]{1,3}|192\.168|172\.(1[6-9]|2[0-9]|3[01])|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7]))\.[0-9]{1,3}\.[0-9]{1,3}|(^|[^0-9A-Za-z:])[Ff][Dd][0-9A-Fa-f]{2}:[0-9A-Fa-f]{0,4}:	[0-9.]+\.0/[0-9]+'
  'private-host	[A-Za-z0-9-]+\.(ts\.net|home\.arpa|local|lan)([^A-Za-z0-9._-]|\.?$)	([A-Za-z0-9-]+\.)*example\.(ts\.net|local|lan)|com\.apple\.TimeMachine(\.[0-9a-z-]*)?\.local'
)

# Reads "commit<TAB>text" lines from a file and reports the commits that match.
check() {
  local input=$1 rule name pattern allowed hits
  cut -f1 "$input" >"$scratch/places"
  cut -f2- "$input" >"$scratch/text"
  for rule in "${rules[@]}"; do
    IFS=$'\t' read -r name pattern allowed <<<"$rule"
    if [ -n "$allowed" ]; then
      # The name must end here, so example.com.evil.test is no exception.
      sed -E "s#($allowed)\.?([^A-Za-z0-9._-]|\$)# #g" "$scratch/text" >"$scratch/clean"
    else
      cp "$scratch/text" "$scratch/clean"
    fi
    hits=$(places -E -e "$pattern" "$scratch/clean")
    report "$name" "$hits"
  done
  if [ -f "$scratch/words" ]; then
    hits=$(places -iF -f "$scratch/words" "$scratch/text")
    report private-word "$hits"
  fi
}

# Runs grep and prints where it matched. Only grep's "no match" is not an error.
places() {
  local status=0
  grep -an "$@" >"$scratch/hits" || status=$?
  [ "$status" -le 1 ] || exit 2
  cut -d: -f1 "$scratch/hits" | awk 'NR == FNR {hit[$1]; next} FNR in hit' - "$scratch/places" | sort -u
}

report() {
  [ -n "$2" ] || return 0
  found=1
  while IFS= read -r place; do echo "scan: $1 in $place" >&2; done <<<"$2"
}

# Every line and file name ever added counts, in every commit: a later deletion
# does not unpublish it. One pass over the history keeps this fast.
git -c core.quotePath=false -c log.showRoot=true log -p -m -U0 --text --no-renames --no-relative \
  --no-ext-diff --no-textconv --no-color --src-prefix=a/ --dst-prefix=b/ --format='commit %H' HEAD --tags |
  tr -d '\000' |
  awk '/^commit / {commit=$2; next} /^(\+|diff --git )/ {print commit "\t" $0}' >"$scratch/contents"

# Raw objects show what a log leaves out, such as a merged tag's author.
{
  git rev-list HEAD --tags
  git for-each-ref --format='%(if:equals=tag)%(objecttype)%(then)%(objectname)%(end)' refs/tags | grep . || true
} | git cat-file --batch |
  tr -d '\000' |
  awk '/^[0-9a-f]+ (commit|tag) [0-9]+$/ {object=$1; next} {print object "\t" $0}' >"$scratch/objects"
git for-each-ref --format='%(objectname)%09%(refname)' refs/tags >>"$scratch/objects"

check "$scratch/contents"
check "$scratch/objects"

if [ "$found" -ne 0 ]; then
  echo "scan: private values found; see them with 'git show <commit>'" >&2
  exit 1
fi
echo "scan: $(git rev-list --count HEAD) commits are clean"
