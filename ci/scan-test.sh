#!/usr/bin/env bash
# Plants forbidden values, one per commit, and requires ci/scan.sh to refuse
# each of them by the right rule. Also requires ordinary text to pass.
# The values are assembled at run time, so this file itself stays clean.
set -euo pipefail
# As a Git hook, these variables would point the test at the real repository.
unset $(git rev-parse --local-env-vars)
[ "${1:-}" != --hook-check ] || exec git init -q "$2"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null

here=$(cd "$(dirname "$0")" && pwd)
scan=$here/scan.sh self=$here/scan-test.sh
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
at=@ x20=abcdefghij0123456789 x40=abcdefghij0123456789abcdefghij0123456789
count=0

fail() {
  echo "scan-test: $1" >&2
  exit 1
}

fresh() {
  rm -rf "$scratch/repo" "$scratch/expected"
  git init -q -b main "$scratch/repo"
  cd "$scratch/repo"
  git config user.name Example
  git config user.email "dev${at}example.com"
  git commit -q --allow-empty -m 'Start'
}

# The newest commit must be refused by this rule.
expect() { echo "scan: $1 in $(git rev-parse "${2:-HEAD}")" >>"$scratch/expected"; count=$((count + 1)); }

plant() {
  printf 'first line\nvalue: %s\n' "$2" >planted.txt
  git add . && git commit -qm "Plant a value for $1"
  expect "$1"
  echo clean >planted.txt && git add . && git commit -qm 'Remove it'
}

# Findings must match exactly: nothing missed, nothing extra, nothing printed.
verify() {
  local status=0
  "$scan" "$@" >"$scratch/out" 2>&1 || status=$?
  [ "$status" -eq 1 ] || { cat "$scratch/out" >&2; fail "expected exit 1, got $status"; }
  diff <(sort -u "$scratch/expected") <(grep ' in [0-9a-f]*$' "$scratch/out" | sort -u) >&2 ||
    fail "the findings differ (< expected, > found)"
}

fresh
plant home-path "/Us""ers/someone/project"
plant home-path "/Users/example and /ho""me/someone"
plant home-path "file:///Us""ers/someone"
plant home-path "C:\\Us""ers\\someone"
plant home-path "\\/Us""ers\\/someone"
plant home-path "%2FUs""ers%2Fsomeone"
plant home-path "~/state/-Us""ers-someone-work"
plant home-path "error\\n/Us""ers/someone"
plant home-path "cc -I/Us""ers/someone/inc"
plant home-path "/mnt/c/Us""ers/someone"
plant home-path "/var/ho""me/someone"
plant home-path "/System/Volumes/Data/Us""ers/someone"
plant volume-path "/Vol""umes/Backup"
plant volume-path "/System/Volumes/Data and /Vol""umes/Backup"
plant email "someone${at}company.test"
plant email "someone%40""company.test"
plant email "someone${at}example.com.evil.test"
plant private-key "-----BEGIN OPENSSH PRIV""ATE KEY-----"
plant private-key "-----BEGIN PGP PRIV""ATE KEY BLOCK-----"
plant private-key "AGE-SECRET""-KEY-1ABC"
plant private-key "PuTTY-User""-Key-File-3: ssh-ed25519"
for token in "gh""p_$x40" "github""_pat_$x40" "glp""at-$x20" "s""k-$x20" "s""k_live_$x20" \
  "tsk""ey-auth-$x20" "np""m_$x40" "ci""o${x40:0:32}" "AI""za$x40" "AK""IAABCDEFGHIJ012345" \
  "AS""IAABCDEFGHIJ012345" "xo""xb-$x20" "ey""J$x20.ey""J$x20"; do
  plant token "$token"
done
plant token "A=1\\ngh""p_$x40"
plant private-address "192"".168.1.20"
plant private-address "10"".0.0.7"
plant private-address "172"".20.0.7"
plant private-address "100"".101.102.103"
plant private-address "fd""7a:115c:a1e0::1"
plant private-host "studio.tail1234.ts"".net"
plant private-host "someones-macbook-pro.lo""cal"
plant private-host "nas.la""n:8080"

echo "someone${at}company.test" >"$(printf 'text\001with\000')binary.bin"
printf '\000\001' >>*binary.bin
git add . && git commit -qm 'Add a binary file' && expect email
echo x >"someone${at}company.test" && git add . && git commit -qm 'Add a file' && expect email
git commit -q --allow-empty -m "Ask someone${at}company.test" && expect email
GIT_AUTHOR_EMAIL="someone${at}company.test" git commit -q --allow-empty -m Author && expect email
GIT_COMMITTER_EMAIL="someone${at}company.test" git commit -q --allow-empty -m Committer && expect email

# A value that exists only in the merge itself.
git checkout -q -b side HEAD~1 && git commit -q --allow-empty -m Side && git checkout -q main
git merge -q --no-ff --no-commit side
echo "someone${at}company.test" >merged.txt && git add . && git commit -qm Merge && expect email

git -c user.email="someone${at}company.test" tag -a v1 -m One && expect email v1
git commit -q --allow-empty -m Tagged
git tag "someone${at}company.test" && expect email
# Reachable only through a tag.
git checkout -q -b aside && git commit -q --allow-empty -m "Ask someone${at}company.test" && expect email
git tag v2 && git checkout -q main && git branch -q -D aside
echo 'Codename Bluebird' >notes.txt && git add . && git commit -qm Notes && expect private-word
printf '  bluebird \r\n\r\n' >"$scratch/words"
verify --words "$scratch/words"

# A part of the history must not pass for the whole.
git clone -q --depth 1 "file://$scratch/repo" "$scratch/shallow"
for arguments in "" "--word $scratch/words" "--words=$scratch/words" "--words $scratch"; do
  status=0
  (if [ -z "$arguments" ]; then cd "$scratch/shallow"; fi; "$scan" $arguments) >/dev/null 2>&1 || status=$?
  [ "$status" -eq 2 ] || fail "'$arguments' gave exit $status instead of 2"
done

fresh
mkdir -p src/home docs
echo x >src/home/mod.rs && echo x >"docs/logo${at}2x.png"
cat >ordinary.txt <<TEXT
Mail dev${at}example.com. It lives in /Users/example. Or in /home/example/work, /Users/example/work.
background-task-scheduler-configuration-file and fleet-disk-encryption-status-report
The range 192.168.0.0/16 is private. Homebrew uses /home/linuxbrew/.linuxbrew.
user${at}1000.service desk.example.ts.net ~/.local/state https://example.com/home/index
version 10.0.1 and settings.local.json
The volume /System/Volumes/Data has com.apple.TimeMachine.2026-01-05-143012.local
TEXT
git add . && git commit -qm "Add ordinary text

Co-Authored-By: Example <noreply${at}anthropic.com>"
"$scan" >"$scratch/out" 2>&1 || { cat "$scratch/out" >&2; fail "ordinary text was refused"; }

# Run by a hook, this test must stay away from the repository of that hook.
git init -q "$scratch/real"
before=$(cat "$scratch/real/.git/config")
GIT_DIR="$scratch/real/.git" GIT_WORK_TREE="$scratch/real" "$self" --hook-check "$scratch/other"
[ -d "$scratch/other/.git" ] && [ "$before" = "$(cat "$scratch/real/.git/config")" ] ||
  fail "a hook can make this test write to a real repository"

echo "scan-test: $count planted values were refused, ordinary text was accepted"
