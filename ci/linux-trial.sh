#!/usr/bin/env bash
# Walks the route of somebody who uses Fleet, with exactly the program in a package: from
# the installer to a second computer and back. The two computers are two users of this one,
# with the real sshd between them, on the loopback network.
#
# Usage: ci/linux-trial.sh FOLDER, with fleet-<version>-linux-x86_64.tar.gz, SHA256SUMS and
# install.sh, as ci/package.sh and a release have them.
#
# It makes users, starts services and uses sudo, and cleans up nothing. So it only runs on
# a computer of GitHub that is thrown away afterwards.
set -euo pipefail
export LC_ALL=C.UTF-8

stop() {
  echo "linux-trial: $1" >&2
  exit 2
}

[ "${GITHUB_ACTIONS:-}" = true ] && [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] ||
  stop "this only runs on a computer of GitHub Actions, because it changes the whole computer"
[ "$(uname -sm)" = "Linux x86_64" ] || stop "this is for Linux on x86-64"
[ $# -eq 1 ] || stop "usage: ci/linux-trial.sh FOLDER"
package=$(cd "$1" && pwd)
archive=$(echo "$package"/fleet-*-linux-x86_64.tar.gz)
[ -f "$archive" ] || stop "there is no single package for Linux in $1"
here=$(cd "$(dirname "$0")" && pwd)

# The controller, the target, and a user without a session.
desk=trial-desk laptop=trial-laptop guest=trial-guest
port=2226
# What the controller keeps next to its configuration.
sources=.config/fleet/skills
scratch=$(mktemp -d)
said=$scratch/said told=$scratch/told
count=0
# The users below cannot read the folder of this one.
cd /

# --- What every section uses ---

section() { printf '\n== %s\n' "$1"; }

ok() {
  count=$((count + 1))
  echo "  ok: $1"
}

fail() {
  echo "  FAILED: $1" >&2
  [ ! -s "$said" ] || { echo "--- standard output" && head -c 6000 "$said" && echo; } >&2
  [ ! -s "$told" ] || { echo "--- standard error" && head -c 6000 "$told"; } >&2
  exit 1
}

# Usage: check TEXT COMMAND...
check() {
  local text=$1
  shift
  "$@" || fail "$text"
  ok "$text"
}

home() { getent passwd "$1" | cut -d: -f6; }

# Usage: login USER, which sets `start` to what gives a command only what a login gives it.
login() {
  local home
  home=$(home "$1")
  start=(sudo -n -u "$1" env -i -C "$home" HOME="$home" USER="$1" LOGNAME="$1" SHELL=/bin/bash
    LC_ALL=C.UTF-8 PATH="$home/.local/bin:/usr/local/bin:/usr/bin:/bin")
}

# Usage: as USER COMMAND...
as() {
  local start
  login "$1"
  shift
  "${start[@]}" "$@"
}

# Usage: run_fleet USER ARGUMENT... sets `code` to how it ended.
run_fleet() {
  local user=$1
  shift
  code=0
  as "$user" fleet "$@" --json >"$said" 2>"$told" || code=$?
  echo "  ${user#trial-}\$ fleet $* (exit $code)"
}

# Usage: fleet USER EXIT ARGUMENT... It has to end with that code, and with one document.
fleet() {
  local user=$1 wanted=$2 code
  shift 2
  run_fleet "$user" "$@"
  [ "$code" -eq "$wanted" ] || fail "it ended with $code and not with $wanted"
  jq -es 'length == 1 and (.[0] | has("schema") and has("version") and has("data"))' "$said" >/dev/null ||
    fail "that is not one JSON document"
}

# Usage: says TEXT FILTER [JQ OPTION...], about the last answer
says() {
  local text=$1 filter=$2
  shift 2
  jq -e "$@" "$filter" "$said" >/dev/null || fail "$text"
  ok "$text"
}

# Usage: approve EXIT ARGUMENT... asks for the code as an agent does, and passes on the yes.
approve() {
  local wanted=$1 code
  shift
  fleet $desk 4 "$@"
  says "without a yes it only shows the list" '.data.code == "approval-required"'
  code=$(jq -r .data.message "$said" | sed -n "s/.*'--yes \([0-9a-f]*\)'.*/\1/p")
  [ -n "$code" ] || fail "there is no code to pass on"
  fleet $desk "$wanted" "$@" --yes "$code"
}

# Usage: tree USER FOLDER prints one digest of the names, contents and executable files. One
# that is not there is the same as no other.
tree() {
  as "$1" sh -c 'cd "$1/" || { echo "nothing, says process $$"; exit; }
    find . -type f | sort | while read -r file; do
      [ ! -x "$file" ] || echo executable; sha256sum "$file"; done | sha256sum' - "$2"
}

# Usage: write USER FILE, from standard input
write() { as "$1" sh -c 'mkdir -p "$(dirname "$1")" && cat >"$1"' - "$2"; }

# Usage: skill FOLDER NAME TEXT writes an invented skill on the controller.
skill() {
  printf -- '---\nname: %s\ndescription: An invented skill for a trial.\n---\n\n%s\n' "$2" "$3" |
    write $desk "$1/$2/SKILL.md"
}

# Usage: has USER FILE TEXT
has() { as "$1" grep -qxF -- "$3" "$2"; }

# Usage: everywhere TEXT says whether both computers have the skill and the instructions with it.
everywhere() {
  local user file
  for user in $desk $laptop; do
    for file in .claude/skills/trial-note/SKILL.md .agents/skills/trial-note/SKILL.md .claude/CLAUDE.md .codex/AGENTS.md; do
      has "$user" "$file" "$1" || { echo "  $user has another ~/$file" >&2 && return 1; }
    done
  done
}

is_link() { as "$1" test -L "$2"; }

# --- The sections ---

facts() {
  section "This computer"
  grep -E '^(PRETTY_NAME|VERSION_ID)=' /etc/os-release
  echo "$(uname -srm), $(systemctl --version | head -1), $(getconf GNU_LIBC_VERSION), $(ssh -V 2>&1)"
  check "systemd is the first process" [ "$(ps -p 1 -o comm=)" = systemd ]
  sha256sum "$archive" | sed 's, .*/,  ,'
}

users() {
  section "Three new users"
  local user
  for user in $desk $laptop $guest; do
    sudo useradd --create-home --shell /bin/bash "$user"
    # The image of GitHub has access lists on /home that open every new file to others, also
    # the key that ssh-keygen makes. An ordinary Ubuntu does not.
    sudo setfacl -Rb "$(home "$user")"
  done
  # That image also sends every login to the settings and the session of its own user.
  sudo sed -i '/^XDG_/d' /etc/environment
  ! getent group docker >/dev/null || sudo usermod -aG docker $desk
  ok "$desk, $laptop and $guest"
}

install_fleet() {
  section "Install"
  sudo cp -r "$package" "$(home $desk)/download"
  sudo chown -R $desk: "$(home $desk)/download"
  # As in an account that never had a program of its own.
  as $desk env PATH=/usr/bin:/bin FLEET_INSTALL_FROM="file://$(home $desk)/download" sh download/install.sh
  local version
  version=$(basename "$archive" -linux-x86_64.tar.gz)
  version=${version#fleet-}
  tar -xzOf "$archive" "$(basename "$archive" .tar.gz)/fleet" >"$scratch/fleet"
  program=$(sha256sum <"$scratch/fleet")
  check "it is the program of the package" is_program $desk
  fleet $desk 0 version
  says "it is version $version for linux-x86_64" \
    '.data.program == $version and .data.platform == "linux-x86_64"' --arg version "$version"
  check "a new terminal finds it" [ "$(as $desk env PATH=/usr/bin:/bin bash -ic 'command -v fleet' 2>/dev/null)" = \
    "$(home $desk)/.local/bin/fleet" ]
}

is_program() { [ "$(as "$1" sha256sum .local/bin/fleet | cut -d' ' -f1)" = "${program%% *}" ]; }

share() {
  section "Share a skill and general instructions"
  as $desk mkdir -p .claude/skills/trial-note .codex
  skill .claude/skills trial-note 'The first text.'
  printf '#!/bin/sh\necho invented\n' | write $desk .claude/skills/trial-note/scripts/say.sh
  as $desk chmod 755 .claude/skills/trial-note/scripts/say.sh
  echo 'The first text.' | write $desk .claude/CLAUDE.md
  local before
  before=$(tree $desk .claude)

  fleet $desk 4 share --yes 00000000
  says "a wrong code is refused" '.data.code == "not-approved"'
  check "nothing changed" [ "$(tree $desk .claude)" = "$before" ]
  approve 0 share
  local undo
  undo=$(jq -r .data.sync.id "$said")
  check "the skill is a link now" is_link $desk .claude/skills/trial-note
  check "the other tool has the same files" \
    [ "$(tree $desk .agents/skills/trial-note)" = "$(tree $desk .claude/skills/trial-note)" ]
  check "both tools have the text" [ "$(as $desk cat .claude/CLAUDE.md .codex/AGENTS.md | sort -u)" = 'The first text.' ]

  fleet $desk 0 rollback "$undo"
  check "the undo puts back exactly what was there" [ "$(tree $desk .claude)" = "$before" ]
  check "it is a folder again" as $desk sh -c '[ ! -L .claude/skills/trial-note ] && [ ! -e .codex/AGENTS.md ]'
  fleet $desk 0 sync --same
  check "a sync places it again" is_link $desk .claude/skills/trial-note
}

start_sshd() {
  "$here/sshd.sh"
  sudo mkdir -p /run/sshd
  sudo ssh-keygen -q -t ed25519 -N '' -f "$scratch/host"
  # With PAM, as every Ubuntu has it: only then a login has a session of systemd.
  cat >"$scratch/sshd_config" <<TEXT
ListenAddress 127.0.0.1
Port $port
HostKey $scratch/host
PidFile none
UsePAM yes
PasswordAuthentication no
KbdInteractiveAuthentication no
AllowUsers $laptop
TEXT
  sudo /usr/sbin/sshd -f "$scratch/sshd_config"
  as $desk mkdir -m 700 .ssh
  as $desk ssh-keygen -q -t ed25519 -N '' -C trial -f .ssh/trial
  write $desk .ssh/trial-config <<TEXT
Host laptop
  HostName 127.0.0.1
  Port $port
  User $laptop
  IdentityFile ~/.ssh/trial
  IdentitiesOnly yes
  IdentityAgent none
  UserKnownHostsFile ~/.ssh/trial-known
TEXT
}

add() {
  section "Add a second computer"
  start_sshd
  as $laptop mkdir .claude .codex
  local route=(laptop --ssh-config "$(home $desk)/.ssh/trial-config")
  fleet $desk 5 add "${route[@]}"
  says "a host that ssh does not know is not trusted" '.data.code == "not-reachable"'
  check "it says how to compare the key" grep -q ssh_host_ed25519_key.pub "$told"
  echo "[127.0.0.1]:$port $(sudo cat "$scratch/host.pub")" | write $desk .ssh/trial-known
  fleet $desk 5 add "${route[@]}"
  says "without a key nobody gets in" '.data.code == "not-reachable"'
  as $laptop mkdir -m 700 .ssh
  as $desk cat .ssh/trial.pub | write $laptop .ssh/authorized_keys

  approve 0 add "${route[@]}"
  says "it was installed, paired and configured" '.data.steps == ["installed", "paired", "configured"]'
  check "the same program is there" is_program $laptop
  check "the skill arrived whole" \
    [ "$(tree $laptop .claude/skills/trial-note)" = "$(tree $desk $sources/trial-note)" ]
  check "its script can be executed there" [ "$(as $laptop .agents/skills/trial-note/scripts/say.sh)" = invented ]
  check "both computers have the first text" everywhere 'The first text.'
  fleet $desk 0 add laptop
  says "a second time there is nothing to do" '.data.steps == [] and .data.sync.id == null'
}

change_and_undo() {
  section "Change it everywhere, and undo that"
  skill $sources trial-note 'The second text.'
  echo 'The second text.' | write $desk .config/fleet/instructions/general.md
  fleet $desk 0 sync
  says "all of both computers changed" '[.data.computers[].skills[] | select(.outcome == "changed")] | length == 8'
  local undo
  undo=$(jq -r .data.id "$said")
  check "both computers have the second text" everywhere 'The second text.'
  fleet $desk 0 sync
  says "another sync has nothing to do" '.data.id == null'
  fleet $desk 0 rollback "$undo"
  check "both computers have the first text again" everywhere 'The first text.'
  fleet $desk 0 sync
  check "the next sync places the second text" everywhere 'The second text.'
}

# What of the target the last answer refused, as product, skill and code
refused() {
  jq -c '[(.data.sync // .data).computers[] | select(.target == "laptop").skills[] |
    select(.outcome == "refused") | [.product, (.skill | sub(".*/"; "")), .reason.code]] | sort' "$said"
}

refuse() {
  section "Something of the other computer is in the way"
  echo 'Not of Fleet.' | write $laptop .claude/skills/trial-two/SKILL.md
  as $laptop rm .codex/AGENTS.md
  echo 'Not of Fleet.' | write $laptop .codex/AGENTS.md
  # The second skill comes in the way that a user adds one.
  skill .claude/skills trial-two 'The first text.'
  approve 5 share
  check "the folder is refused and named" [ "$(refused)" = '[["claude","trial-two","not-managed"]]' ]
  check "the rest of that computer goes on" has $laptop .agents/skills/trial-two/SKILL.md 'The first text.'
  fleet $desk 5 sync
  check "so is the file" \
    [ "$(refused)" = '[["claude","trial-two","not-managed"],["codex","instructions","not-managed"]]' ]
  check "both are as they were" [ "$(as $laptop cat .claude/skills/trial-two/SKILL.md .codex/AGENTS.md | sort -u)" = 'Not of Fleet.' ]
  as $laptop mkdir own
  as $laptop mv .claude/skills/trial-two .codex/AGENTS.md own/
  fleet $desk 0 sync
  check "when they are away, both are placed" everywhere 'The second text.'
  check "the skill too" has $laptop .claude/skills/trial-two/SKILL.md 'The first text.'
}

# --- A connection that breaks ---

# Many files, so that there is something going on for long enough.
large() {
  skill $sources trial-large 'Much of it.'
  as $desk sh -c 'cd "$1" && head -c 12000000 /dev/urandom | split -a 3 -b 40000 - part-' - "$sources/trial-large"
}

# Usage: wait_and_kill MOMENT WHAT, as the system itself. It waits until the target gets files
# (`files`) or carries out a run (`run`). Then it kills the connection, or also the program there.
# A run starts with its first record. A kill between its folder and that record leaves no run.
wait_and_kill() {
  sudo bash -c '
    moment=$1 what=$2 user=$3 state=$4
    now() {
      case $moment in
      files) find "$state/objects" -type f | wc -l ;;
      run) find "$state/runs" -name 000001.json | wc -l ;;
      esac
    }
    least=$(now)
    [ "$moment" = run ] || least=$((least + 20))
    echo ready
    end=$((SECONDS + 15))
    until [ "$(now)" -gt "$least" ]; do [ $SECONDS -lt $end ] || exit 1; done
    [ "$what" = connection ] || pkill -KILL -u "$user" -x fleet
    pkill -KILL -f "^sshd(-session)?: $user"
  ' - "$1" "$2" $laptop "$(home $laptop)/.local/state/fleet"
}

# Usage: cut_off MOMENT WHAT EXIT syncs a new version of the large skill, and breaks the connection
# in the middle. EXIT is what a cut at that moment gives. One that came too late is done again.
# Afterwards `old` and `new` are the trees, and each tool of the target has one of the two.
cut_off() {
  local moment=$1 what=$2 wanted=$3 try code killer
  for try in 1 2 3 4 5; do
    old=$(tree $desk $sources/trial-large)
    large
    new=$(tree $desk $sources/trial-large)
    : >"$scratch/ready"
    wait_and_kill "$moment" "$what" >"$scratch/ready" &
    killer=$!
    until [ -s "$scratch/ready" ]; do sleep 0.05; done
    run_fleet $desk sync
    # Without a connection that it could kill, the code below is another one too.
    wait "$killer" || true
    echo "  try $try: during '$moment' this was killed: $what"
    [ "$code" -ne "$wanted" ] || return 0
    [ "$code" -eq 0 ] || settle
    fleet $desk 0 sync
  done
  fail "no connection broke at the right moment"
}

error_there() { jq -r '.data.computers[] | select(.target == "laptop").error.code' "$said"; }

# Which of both trees the tools of the target have. Anything else is neither before nor after.
which_there() {
  local tool now
  for tool in .claude .agents; do
    now=$(tree $laptop $tool/skills/trial-large)
    case $now in "$old") echo old ;; "$new") echo new ;; *) echo broken ;; esac
  done | sort -u | tr '\n' ' '
}

# Finishes the run that the last sync could not finish, if there is one.
settle() {
  local run code
  run_fleet $desk sync
  run=$(jq -r '.data.computers[] | select(.target == "laptop").error.message // ""' "$said" |
    sed -n "s/.*fleet reconcile \([0-9a-f]*\).*/\1/p")
  [ -z "$run" ] || fleet $desk 0 reconcile "$run"
}

interrupt() {
  section "The connection breaks while files are sent"
  large
  as $desk sed -i "s,\"$desk/trial-note\",& \, \"$desk/trial-large\"," .config/fleet/fleet.toml
  fleet $desk 0 sync
  cut_off files connection 5
  check "it says that there is no connection" [ "$(error_there)" = not-reachable ]
  check "the target is as before" [ "$(which_there)" = "old " ]
  fleet $desk 0 sync
  check "the same command finishes it" [ "$(which_there)" = "new " ]

  section "The connection breaks during a run"
  cut_off run connection 6
  local run
  run=$(jq -r '.data.computers[].skills[] | select(.outcome == "unknown").run' "$said")
  check "it says that nobody knows how run ${run:0:8} ended" [ -n "$run" ]
  echo "  the target has: $(which_there)"
  local end=$((SECONDS + 30)) state='' code
  until [ "$state" = committed ] || [ $SECONDS -gt $end ]; do
    run_fleet $desk inspect "$run"
    state=$(jq -r .data.state "$said")
  done
  check "the target finished that run by itself" [ "$state" = committed ]
  fleet $desk 0 sync
  check "the same command does the rest" [ "$(which_there)" = "new " ]

  section "Fleet on the target is killed during a run"
  cut_off run everything 6
  run=$(jq -r '.data.computers[].skills[] | select(.outcome == "unknown").run' "$said")
  check "it says that nobody knows how run ${run:0:8} ended" [ -n "$run" ]
  local there
  there=$(which_there)
  check "the target is as before or as after: $there" [ "${there#*broken}" = "$there" ]
  fleet $desk 6 sync
  check "nothing more is tried there" [ "$(error_there)" = unsettled-run ]
  says "it names the command that solves it" \
    '.data.computers[] | select(.target == "laptop").error.message | contains("fleet reconcile " + $run)' --arg run "${run:0:8}"
  fleet $desk 0 reconcile "$run"
  says "that settles the run" '.data.state == "committed" or .data.state == "rolled-back" or .data.state == "abandoned"'
  echo "  it is $(jq -r .data.state "$said") now, and the target has: $(which_there)"
  fleet $desk 0 sync
  check "the same command finishes it" [ "$(which_there)" = "new " ]
}

# --- Looking ---

project() {
  as "$1" sh -ec '
    export GIT_AUTHOR_NAME=Trial GIT_COMMITTER_NAME=Trial
    export GIT_AUTHOR_EMAIL=trial@example.com GIT_COMMITTER_EMAIL=trial@example.com
    git init -q -b main Projects/shop && cd Projects/shop
    echo one >file && git add file && git commit -qm one
    git worktree add -q -b pay ../../worktrees/pay && echo two >../../worktrees/pay/new'
}

# Usage: states STATE... says whether each source of the last answer has one of these
states() {
  printf '  '
  jq -c '[.data | paths(objects | has("read_at_ms") and has("state")) as $at | {($at | join(".")): getpath($at).state}] | add' "$said"
  jq -e '[.data | .. | objects | select(has("read_at_ms") and has("state")).state] |
    length > 0 and all(IN($ARGS.positional[]))' --args "$@" <"$said" >/dev/null
}

look() {
  local where there=("$@")
  where="${*:-here}"
  fleet $desk 0 status --refresh "${there[@]}"
  says "status $where: three values, all measured now" \
    '[.data.cpu, .data.memory, .data.disk] | all(.reading.last_good != null and .reading.failure == null)'
  fleet $desk 0 computer "${there[@]}"
  says "computer $where: this system and this kernel" \
    '.data.system.data | .platform == "linux-x86_64" and .name == $name and (.kernel | contains($kernel))' \
    --arg name "$(sed -n 's/^PRETTY_NAME="\(.*\)"/\1/p' /etc/os-release)" --arg kernel "$(uname -r)"
  fleet $desk 0 processes "${there[@]}"
  check "processes $where: all of them" states complete
  says "with the first one" '.data.processes.data.processes | any(.pid == 1 and .name == "systemd" and .user == "root")'
  fleet $desk 0 disk --refresh "${there[@]}"
  check "disk $where: everything was read" states complete
  says "with the size of the home folder" '.data.scan.data.all.disk_bytes > 8000000'
  fleet $desk 0 projects --refresh "${there[@]}"
  check "projects $where: everything was read" states complete absent
  says "with the project and its two checkouts" '[.data.projects.data.projects[] | [.name, (.checkouts | length)]] == [["shop", 2]]'
  fleet $desk 0 worktrees --refresh "${there[@]}"
  check "worktrees $where: everything was read" states complete partial absent
  says "with the one that has to stay" \
    '.data.worktrees.data.worktrees | length == 1 and (.[0].verdict | .state == "protected" and (.reasons | any(. == "untracked")))'
}

looking() {
  section "Look at both computers"
  project $desk
  project $laptop
  look
  look --target laptop
  fleet $desk 0 status --all --refresh
  says "status of all: two computers, all measured now" \
    '.data.computers | length == 2 and all(.error == null and .cpu.is_current and .memory.is_current and .disk.is_current)'
}

# --- Services ---

# Usage: session USER gives this user a session of systemd that stays, with two services.
session() {
  local run
  run=/run/user/$(id -u "$1")
  sudo loginctl enable-linger "$1"
  local end=$((SECONDS + 20))
  until sudo test -S "$run/bus"; do
    [ $SECONDS -lt $end ] || fail "$1 got no session"
    sleep 0.1
  done
  printf '[Service]\nExecStart=/usr/bin/sleep infinity\n' | write "$1" .config/systemd/user/trial-runs.service
  printf '[Service]\nExecStart=/bin/sh -c "exit 3"\n' | write "$1" .config/systemd/user/trial-fails.service
  as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user daemon-reload
  as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user start trial-runs trial-fails
}

# Usage: agent USER NAME starts this agent for keys, as Ubuntu does. It guards its memory.
agent() {
  local run pid name=$2
  run=/run/user/$(id -u "$1")
  as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user start "$name.service"
  pid=$(as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user show -P MainPID "$name.service")
  for _ in {1..50}; do
    [ "$(cat "/proc/$pid/comm")" != "$name" ] || as "$1" readlink "/proc/$pid/cwd" || break
    sleep 0.1
  done
  check "the $name of ${1#trial-} runs" [ "$(cat "/proc/$pid/comm")" = "$name" ]
  check "it does not show what it uses" as "$1" sh -c "! readlink /proc/$pid/cwd"
}

# Usage: timers USER gives this user a timer, and the computer another one.
timers() {
  local run
  run=/run/user/$(id -u "$1")
  printf '[Timer]\nOnCalendar=2099-01-01 12:00:00 UTC\nUnit=trial-runs.service\n' |
    write "$1" .config/systemd/user/trial-later.timer
  as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user daemon-reload
  as "$1" env XDG_RUNTIME_DIR="$run" systemctl --user start trial-later.timer
  printf '[Timer]\nOnCalendar=2099-01-01 12:00:00 UTC\nUnit=trial-system.service\n' |
    sudo tee /etc/systemd/system/trial-system.timer >/dev/null
  printf '[Service]\nExecStart=/bin/true\n' | sudo tee /etc/systemd/system/trial-system.service >/dev/null
  sudo systemctl daemon-reload
  sudo systemctl start trial-system.timer
}

# The timer of the user, and that of the system
has_timers() {
  local one='[.name, .state, .starts, .next_ms]'
  says "the timer of the user is right" ".data.timers.user | .state == \"complete\" and
    ([.data.timers[] | select(.name | startswith(\"trial-\")) | $one] ==
    [[\"trial-later\", \"waiting\", \"trial-runs.service\", 4070952000000]])"
  says "so is that of the system" ".data.timers.system | .state == \"complete\" and
    ([.data.timers[] | select(.name | startswith(\"trial-\")) | $one] ==
    [[\"trial-system\", \"waiting\", \"trial-system.service\", 4070952000000]])"
}

# The two services of the user, and one of the system
has_services() {
  says "the services of the user are right" '.data.user | .state == "complete" and
    ([.data.services[] | select(.name | startswith("trial-")) | [.name, .state, .last_exit, .pid != null]] | sort) ==
    [["trial-fails", "failed", 3, false], ["trial-runs", "running", null, true]]'
  says "so are those of the system" '.data.system | .state == "complete" and
    any(.data.services[]; .name == "systemd-journald" and .state == "running" and .pid != null)'
}

services() {
  section "Services"
  session $desk
  session $laptop
  timers $desk
  timers $laptop
  local docker=0
  [ ! -S /var/run/docker.sock ] || docker=1
  fleet $desk 0 services
  has_services
  has_timers
  [ $docker = 0 ] || says "Docker answers a user who may use it" '.data.docker.state == "complete"'
  # That user is not in the group of Docker.
  fleet $desk $docker services --target laptop
  has_services
  has_timers
  [ $docker = 0 ] || says "Docker that does not answer is no empty list" '.data.docker | .state == "failed" and .data == null'

  # The folders too, or they belong to root and Fleet cannot make its state folder.
  sudo install -d -o $guest -g $guest "$(home $guest)/.local" "$(home $guest)/.local/bin"
  sudo install -D -o $guest -g $guest -m 755 "$scratch/fleet" "$(home $guest)/.local/bin/fleet"
  check "the guest has no session" [ ! -e "/run/user/$(id -u $guest)" ]
  fleet $guest $docker services
  says "without a session there is no empty list, but a reason" \
    '[.data.user, .data.timers.user] | all(.state == "absent" and .data == null and .problems[0].error.code == "not-reachable")'
  says "the system is still there" '[.data.system, .data.timers.system] | all(.state == "complete")'
}

# The real systemd: that the timer comes back is something that no script can stand for.
monitored() {
  section "Measure by itself"
  local units=.config/systemd/user
  fleet $desk 0 monitor
  says "it is off until somebody asks for it" '.data.state == "off" and .data.problem == null'
  fleet $desk 0 monitor start
  says "it is on, and stays on without a login" '.data.state == "on" and .data.needs_login == false'
  # Something else measured it before, so only what comes after that is of the timer.
  local end=$((SECONDS + 200)) last times=0 now
  last=$(jq -r '.data.last_ms // 0' "$said")
  until [ $times = 2 ] || [ $SECONDS -gt $end ]; do
    sleep 1
    fleet $desk 0 monitor
    now=$(jq -r '.data.last_ms // 0' "$said")
    [ "$now" -le "$last" ] || times=$((times + 1))
    last=$now
  done
  check "the timer measures again and again" [ $times = 2 ]
  fleet $desk 0 services
  says "the service ended well" '[.data.user.data.services[] | select(.name | startswith("fleet-monitor"))] | all(.state != "failed")'
  as $desk rm $units/fleet-monitor.service $units/fleet-monitor.timer $units/timers.target.wants/fleet-monitor.timer
  fleet $desk 1 monitor
  says "without its files it is not certain" '.data.state == "incomplete"'
  fleet $desk 0 monitor start
  says "and a start repairs that" '.data.state == "on"'
  as $desk rm $units/fleet-monitor.service $units/fleet-monitor.timer $units/timers.target.wants/fleet-monitor.timer
  fleet $desk 0 monitor stop
  says "it is off again" '.data.state == "off"'
  check "nothing of it stays behind" [ -z "$(as $desk find $units -name 'fleet-monitor*')" ]
  fleet $guest 5 monitor start
  says "without a session it says why it cannot" '.data.code == "not-reachable"'
  check "and leaves nothing" [ -z "$(as $guest find . -name 'fleet-monitor*')" ]
}

# --- Permission ---

# Types what a person types: yes on the target, and the code on the controller. The code is
# never shown here, because everybody can read this log.
pair_by_hand() {
  cat >"$scratch/pair.py" <<'TEXT'
import os, pty, re, signal, sys

def typed(command, question, answer):
    child, terminal = pty.fork()
    if child == 0:
        os.execvp(command[0], command)
    text, is_asked = b"", False
    while True:
        try:
            part = os.read(terminal, 4096)
        except OSError:
            part = b""
        if not part:
            break
        text += part
        if not is_asked and question in text:
            is_asked = True
            os.write(terminal, answer + b"\n")
    code = os.waitstatus_to_exitcode(os.waitpid(child, 0)[1])
    if not is_asked or code != 0:
        sys.exit(f"'{' '.join(command[-3:])}' asked: {is_asked}, and ended with {code}")
    return text

signal.alarm(60)
at = sys.argv.index("--")
offer, accept = sys.argv[1:at], sys.argv[at + 1:]
shown = typed(offer, b"Anything else changes nothing: ", b"yes")
code = re.search(rb"Code: ([0-9A-Za-z-]+)", shown).group(1)
if code in typed(accept, b"(stays hidden): ", code):
    sys.exit("the code was shown while it was typed")
TEXT
  local start offer
  login $laptop
  offer=("${start[@]}" fleet pair offer --target laptop --owner "$desk"
    --product "claude=$(home $laptop)/.claude/skills" --product "codex=$(home $laptop)/.agents/skills")
  login $desk
  python3 -I "$scratch/pair.py" "${offer[@]}" -- "${start[@]}" fleet pair accept laptop
}

permission() {
  section "Without permission"
  fleet $laptop 0 pair revoke
  skill $sources trial-note 'The third text.'
  echo 'The third text.' | write $desk .config/fleet/instructions/general.md
  fleet $desk 5 sync
  check "after a revoke the target answers nothing" [ "$(error_there)" = not-paired ]
  check "it keeps what it had" has $laptop .claude/skills/trial-note/SKILL.md 'The second text.'

  check "a person can pair by hand, for skills alone" pair_by_hand
  fleet $desk 5 sync
  check "the skill arrives" has $laptop .claude/skills/trial-note/SKILL.md 'The third text.'
  check "the instructions are refused" \
    [ "$(refused)" = '[["claude","instructions","not-permitted"],["codex","instructions","not-permitted"]]' ]
  check "they stay as they were" has $laptop .claude/CLAUDE.md 'The second text.'
  fleet $desk 4 services stop trial-container --target laptop
  says "so is another change than a skill" '.data.code == "not-permitted"'

  approve 0 add laptop
  check "a new yes allows it" everywhere 'The third text.'
}

# --- Deleting ---

# Usage: old_projects USER gives this user another ~/Projects, on a disk on which everything is
# three days old. Fleet leaves alone what is new, and Linux lets nobody set back when a file
# came. So this is done to the disk itself while nothing uses it.
old_projects() {
  local at disk=$scratch/disk-$1 path field when
  at=$(home "$1")/Projects
  when=$(($(date +%s) - 3 * 86400))
  as "$1" sh -c 'mv Projects projects-before && mkdir Projects'
  truncate -s 128M "$disk"
  mke2fs -q -t ext4 -I 256 -E "root_owner=$(id -u "$1"):$(id -g "$1")" "$disk"
  sudo mount -o loop "$disk" "$at"
  sudo rmdir "$at/lost+found"
  as "$1" env GIT_AUTHOR_DATE="$when +0000" GIT_COMMITTER_DATE="$when +0000" sh -ec '
    export GIT_AUTHOR_NAME=Trial GIT_COMMITTER_NAME=Trial
    export GIT_AUTHOR_EMAIL=trial@example.com GIT_COMMITTER_EMAIL=trial@example.com
    cd Projects
    git init -q -b main origin && cd origin
    printf "node_modules\n" >.gitignore && echo "{}" >package.json && echo "{}" >package-lock.json
    git add . && git commit -qm one
    cd .. && git clone -q origin site && cd site
    git worktree add -q -b merged ../merged && git worktree add -q -b own ../own
    echo two >../own/new
    mkdir ../outside && echo kept >../outside/file
    for checkout in . ../merged ../own; do
      mkdir -p $checkout/node_modules/a/b
      echo "{}" >$checkout/node_modules/.package-lock.json
      echo a >$checkout/node_modules/a/index.js
      ln -s ../../outside $checkout/node_modules/link
      ln ../outside/file $checkout/node_modules/a/same
    done'
  sudo find "$at" -printf '/%P\n' >"$scratch/paths"
  sudo umount "$at"
  while read -r path; do
    for field in atime ctime mtime crtime; do echo "sif $path $field @$when"; done
  done <"$scratch/paths" >"$scratch/times"
  /usr/sbin/debugfs -w -f "$scratch/times" "$disk" >/dev/null 2>&1
  sudo mount -o loop "$disk" "$at"
  check "everything in ~/Projects of ${1#trial-} is three days old" \
    [ "$(as "$1" find Projects -mmin -4000 -o -cmin -4000)" = '' ]
}

# Usage: refused_folder TEXT CODE FOLDER [--target NAME]
refused_folder() {
  local text=$1 wanted=$2 code
  shift 2
  run_fleet $desk disk clean "$@"
  says "$text" '.data.operation == null and (.data.refused | length == 1) and .data.refused[0].error.code == $wanted' \
    --arg wanted "$wanted"
}

# Usage: deletes USER [--target NAME], about ~/Projects of USER. The controller asks.
deletes() {
  local user=$1 projects before id
  shift
  old_projects "$user"
  agent "$user" ssh-agent
  agent "$user" gpg-agent
  projects=$(home "$user")/Projects
  before=$(tree "$user" Projects)

  refused_folder "a folder that nobody can make again stays" not-permitted "$projects/outside" "$@"
  sudo mount --bind "$projects/outside" "$projects/site/node_modules/a/b"
  refused_folder "so does one with something mounted in it" not-permitted "$projects/site/node_modules" "$@"
  sudo umount "$projects/site/node_modules/a/b"
  sudo mount --bind "$projects/site" /mnt
  refused_folder "so does one that is also at another place" not-permitted "$projects/site/node_modules" "$@"
  sudo umount /mnt
  fleet $desk 0 disk clean "$projects/site/node_modules" --dry-run "$@"
  says "a dry run shows one folder" '.data.operation.body.steps | length == 1'
  check "nothing changed" [ "$(tree "$user" Projects)" = "$before" ]

  approve 0 disk clean "$projects/site/node_modules" "$@"
  says "with a yes it is done" '.data.outcome == "done"'
  check "the folder is gone" as "$user" sh -c '[ ! -e Projects/site/node_modules ]'
  check "what a link leads to, and the other name of a file, are not" \
    [ "$(as "$user" cat Projects/outside/file Projects/own/node_modules/a/same | sort -u)" = kept ]
  check "Git misses nothing" [ "$(as "$user" git -C Projects/site status --porcelain)" = '' ]

  as "$user" touch Projects/own/node_modules/a/new
  refused_folder "what changed just now stays" busy "$projects/own/node_modules" "$@"

  # It looks at the projects that it knows, and these are new.
  fleet $desk 0 projects --refresh "$@"
  fleet $desk 0 worktrees --refresh "$@"
  worktree_id() { jq -r --arg path "$projects/$1" '.data.worktrees.data.worktrees[] | select(.path == $path).id' "$scratch/worktrees"; }
  cp "$said" "$scratch/worktrees"
  run_fleet $desk worktrees remove "$(worktree_id own)" "$@"
  says "a worktree with work of its own stays" \
    '.data.operation == null and .data.refused[0].error.code == "not-permitted"'
  approve 0 worktrees remove "$(worktree_id merged)" "$@"
  says "one that is merged goes" '.data.outcome == "done"'
  check "its folder is gone" as "$user" sh -c '[ ! -e Projects/merged ]'
  check "Git forgot it, and nothing else" \
    [ "$(as "$user" git -C Projects/site worktree list | wc -l)" = 2 ]
  check "its branch is still there" as "$user" git -C Projects/site rev-parse -q --verify merged
  check "the work of the other one too" has "$user" Projects/own/new two
  check "the repository is whole" as "$user" git -C Projects/site fsck --no-progress
}

deleting() {
  section "Delete folders and worktrees here"
  deletes $desk
  section "Delete folders and worktrees on the other computer"
  deletes $laptop --target laptop
}

facts
users
install_fleet
share
add
change_and_undo
refuse
interrupt
looking
services
monitored
# After the services, because the agents need a session.
deleting
permission
printf '\nlinux-trial: %s checks passed with %s\n' "$count" "$(basename "$archive")"
