#!/usr/bin/env bash
# Runs install.sh against made-up releases in a local folder, with a throwaway home
# folder. Whatever is refused must change nothing in that folder. Takes seconds.
set -euo pipefail
install=$(cd "$(dirname "$0")/.." && pwd)/install.sh
scratch=$(mktemp -d)
trap 'chmod -R u+w "$scratch"; rm -rf "$scratch"' EXIT
bin=$scratch/bin home="$scratch/home of alice" releases=$scratch/releases
mark=$(sed -n "s/.*grep -aqF '\([^']*\)'.*/\1/p" "$install")
line='export PATH="$HOME/.local/bin:$PATH" # added by Fleet Core'
count=0
mkdir "$bin" "$scratch/tmp"

fail() {
  echo "install-test: $1" >&2
  [ ! -f "$scratch/said" ] || cat "$scratch/said" >&2
  exit 1
}

fake() {
  printf '#!/bin/sh\n%s\n' "$2" >"$bin/$1"
  chmod +x "$bin/$1"
}

# Usage: system KERNEL MACHINE [IS THIS APPLE SILICON [IS THERE GLIBC]]
system() {
  fake uname "echo '$1 $2'"
  fake sysctl "echo ${3:-0}"
  fake getconf "exit ${4:-0}"
}

# Usage: program VERSION PLATFORM, on standard output. It notes that it was started.
program() {
  printf '#!/bin/sh\n# %s\necho started >>"%s/started"\necho "fleet %s (protocol 1, %s)"\n' "$mark" "$scratch" "$1" "$2"
}

sums() { (cd "$releases" && shasum -a 256 -- *.tar.gz >SHA256SUMS); }

# Usage: release VERSION
release() {
  local platform name
  rm -rf "$releases" "$scratch/made"
  mkdir "$releases"
  for platform in macos-arm64 linux-x86_64; do
    name=fleet-$1-$platform
    mkdir -p "$scratch/made/$name"
    program "$1" "$platform" >"$scratch/made/$name/fleet"
    echo licence >"$scratch/made/$name/LICENSE"
    chmod +x "$scratch/made/$name/fleet"
    tar -C "$scratch/made" -czf "$releases/$name.tar.gz" "$name"
  done
  sums
}

# Usage: pack [TAR OPTION...] makes the archive for this Mac again from what is in $scratch/made.
pack() {
  tar -C "$scratch/made" -czf "$releases/fleet-2.0.0-macos-arm64.tar.gz" "$@"
  sums
}

# With ~/.local/bin, because the installer may leave that behind when it is empty.
fresh() {
  rm -rf "$home"
  mkdir -p "$home/.local/bin"
  system Darwin arm64
  release 2.0.0
}

# Usage: run [NAME=VALUE...]
run() {
  : >"$scratch/started"
  env -u ZDOTDIR -u SUDO_USER -u FLEET_INSTALL_NO_PATH HOME="$home" PATH="$bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    SHELL=/bin/zsh TMPDIR="$scratch/tmp" FLEET_INSTALL_FROM="file://$releases" "$@" sh <"$install" >"$scratch/said" 2>&1
}

says() { grep -qF -- "$1" "$scratch/said" || fail "it does not say: $1"; }

# Everything in the home folder: names, rights, contents and where links lead.
state() {
  (
    cd "$home"
    find . -exec ls -ld {} + | awk '{print $1}'
    find . | sort
    find . -type f -exec shasum {} +
    find . -type l -exec readlink {} \;
  )
}

# Usage: installs VERSION WHAT [NAME=VALUE...]
installs() {
  local version=$1 what=$2
  shift 2
  run "$@" || fail "$what: not installed"
  [ "$("$home/.local/bin/fleet" version | cut -d ' ' -f 2)" = "$version" ] || fail "$what: another version"
  [ "$(ls -A "$home/.local/bin")" = fleet ] || fail "$what: something was left behind"
  [ "$(sed '1,/^Downloading/d' "$scratch/said" | wc -l)" -le 3 ] || fail "$what: it says too much"
  count=$((count + 1))
}

# Usage: refuses TEXT WHAT [NAME=VALUE...]
refuses() {
  local text=$1 what=$2 before
  shift 2
  before=$(state)
  ! run "$@" || fail "$what: not refused"
  says "Fleet was not installed. "
  says "$text"
  diff <(echo "$before") <(state) >&2 || fail "$what: the home folder has changed"
  [ -z "$(ls -A "$scratch/tmp")" ] || fail "$what: a temporary file was left behind"
  count=$((count + 1))
}

lines() { grep -cxF "$line" "$home/$1" || :; }

[ -n "$mark" ] || fail "install.sh has no text to know Fleet Core by"

# --- What works ---

fresh
rm -r "$home/.local"
printf 'alias ll="ls -l"' >"$home/.zshrc"
installs 2.0.0 "a fresh installation"
says "New windows find it, because of a line in $home/.zshrc"
[ "$(cat "$home/.zshrc")" = "alias ll=\"ls -l\"
$line" ] || fail "the line is not alone at the end of .zshrc"
[ "$(HOME="$home" sh -c ". '$home/.zshrc'; command -v fleet")" = "$home/.local/bin/fleet" ] ||
  fail "a new window does not find fleet"
installs 2.0.0 "the same again"
[ "$(lines .zshrc)" = 1 ] || fail "the line was added twice"

release 2.1.0
installs 2.1.0 "a newer version" PATH="$home/.local/bin:$bin:/usr/bin:/bin:/usr/sbin:/sbin"
[ "$(tail -n 1 "$scratch/said")" = "Type next: fleet share" ] || fail "it does not say what is next"
! grep -q PATH "$scratch/said" || fail "it speaks of PATH when that is right"
echo "# $line" >"$home/.zshrc"
installs 2.1.0 "PATH is only right in this window" PATH="$home/.local/bin:$bin:/usr/bin:/bin:/usr/sbin:/sbin"
says "If a new window does not find it, add this line to $home/.zshrc: ${line% # *}"
[ "$(lines .zshrc)" = 0 ] || fail "the line was added although this window finds fleet"
installs 2.1.0 "the line is there as a comment"
installs 2.1.0 "the line is there as a comment and as a line"
[ "$(lines .zshrc)" = 1 ] || fail "with a comment, the line has to be added once"

fresh
fake fleet "touch '$scratch/stranger'"
installs 2.0.0 "another fleet in PATH"
says "comes first in PATH: $bin/fleet"
[ ! -e "$home/.zshrc" ] || fail "another fleet in PATH: the line would hide it"
[ ! -e "$scratch/stranger" ] || fail "an unknown fleet was started"
rm "$bin/fleet"

fresh
installs 2.0.0 "without a line" FLEET_INSTALL_NO_PATH=1
[ ! -e "$home/.zshrc" ] || fail "the line was added although that was switched off"
says "Type next: ~/.local/bin/fleet share"
fresh
installs 2.0.0 "a shell that is not known" SHELL=/usr/bin/fish
[ "$(ls -A "$home")" = .local ] || fail "a startup file was made for an unknown shell"
says "fish_add_path ~/.local/bin"
fresh
echo 'ZDOTDIR=$HOME/zsh' >"$home/.zshenv"
installs 2.0.0 "a folder for zsh that only zsh knows"
[ ! -e "$home/.zshrc" ] || fail "zsh does not read this .zshrc"
says "add this line to the startup file of your shell"
fresh
mkdir "$home/zsh"
installs 2.0.0 "another folder for zsh" ZDOTDIR="$home/zsh"
[ "$(lines zsh/.zshrc)" = 1 ] || fail "zsh does not read this line"

fresh
echo "# mine" >"$home/settings"
ln -s settings "$home/.zshrc"
installs 2.0.0 "a startup file that is a link"
[ "$(cat "$home/settings")" = "# mine" ] && [ -h "$home/.zshrc" ] || fail "a linked startup file was changed"
says "no startup file was changed. To change that, add this line to $home/.zshrc"
fresh
echo "# mine" >"$home/.zshrc"
chmod 400 "$home/.zshrc"
installs 2.0.0 "a startup file that cannot be written"
says "no startup file was changed. To change that, add this line to $home/.zshrc"

# As on a full disk: a file can have 8 KiB, and not a byte more. macOS does not stop
# somebody who adds to a file, so there the startup file is not tried.
full() { (trap '' XFSZ && ulimit -f 8 && run); }
if [ "$(uname)" = Linux ]; then
  fresh
  head -c 8180 /dev/zero | tr '\0' '#' >"$home/.zshrc"
  echo >>"$home/.zshrc"
  full || fail "no room for the line: not installed"
  [ "$(wc -c <"$home/.zshrc")" -gt 8181 ] || fail "nothing of the line was written, so this tests nothing"
  says "Adding a line to $home/.zshrc went wrong. Look at the end of that file."
  says "Type next: ~/.local/bin/fleet share"
  count=$((count + 1))
fi

fresh
installs 2.0.0 "bash on a Mac" SHELL=/bin/bash
[ "$(lines .bash_profile)" = 1 ] || fail "bash on a Mac does not read this line"
fresh
touch "$home/.profile"
installs 2.0.0 "bash on a Mac with a .profile" SHELL=/bin/bash
[ "$(lines .profile)" = 1 ] && [ ! -e "$home/.bash_profile" ] || fail "a new .bash_profile would hide .profile"
fresh
system Linux x86_64
installs 2.0.0 "bash on Linux" SHELL=/bin/bash
[ "$(lines .bashrc)" = 1 ] || fail "bash on Linux does not read this line"
fresh
system Darwin x86_64 1
installs 2.0.0 "a terminal under Rosetta"

# --- What is refused ---

fresh
for computer in "Darwin x86_64" "Linux aarch64" "Linux x86_64 0 1" "MINGW64_NT-10.0 x86_64"; do
  # shellcheck disable=SC2086
  system $computer
  refuses "It runs on Macs with Apple Silicon" "$computer"
done
system Darwin arm64
refuses "without sudo" "the home folder of somebody else" HOME=/usr
fake id "echo 0"
refuses "without sudo" "sudo with the home folder of root" SUDO_USER=alice
installs 2.0.0 "root without sudo"
rm "$bin/id"
fresh
refuses "has to start with https://" "a download that is not protected" FLEET_INSTALL_FROM=http://example.com

fresh
file=$releases/fleet-2.0.0-macos-arm64.tar.gz
byte=$(od -An -tu1 -j 100 -N 1 "$file")
printf "\\$(printf %o $(((byte + 1) % 256)))" | dd of="$file" bs=1 seek=100 conv=notrunc 2>/dev/null
refuses "is not the file that its checksum was made from" "one changed byte"
release 2.0.0
head -c 200 "$file" >"$scratch/half" && mv "$scratch/half" "$file"
refuses "is not the file that its checksum was made from" "half a file"
[ ! -s "$scratch/started" ] || fail "a program with a wrong checksum was started"
rm "$file"
refuses "could not be downloaded" "a missing file"
release 2.0.0
grep -v macos "$releases/SHA256SUMS" >"$scratch/sums" && cp "$scratch/sums" "$releases/SHA256SUMS"
refuses "does not name one file" "no checksum for this system"
echo "$(printf '0%.0s' {1..64})  fleet-1/../../x-macos-arm64.tar.gz" >>"$releases/SHA256SUMS"
refuses "does not name one file" "a path in the list of checksums"
sums
grep macos "$releases/SHA256SUMS" >"$scratch/sums" && cat "$scratch/sums" >>"$releases/SHA256SUMS"
refuses "does not name one file" "two checksums for this system"
rm "$releases/SHA256SUMS"
refuses "could not be downloaded" "no list of checksums"

release 2.0.0
made=$scratch/made/fleet-2.0.0-macos-arm64
mv "$made" "$scratch/made/elsewhere"
pack elsewhere
refuses "could not be unpacked" "a program in another folder"
mv "$scratch/made/elsewhere" "$made"
cp "$made/fleet" "$home/a program"
mv "$made/fleet" "$scratch/made/fleet"
ln -s "$home/a program" "$made/fleet"
pack fleet-2.0.0-macos-arm64
refuses "does not contain Fleet" "a link in the place of the program"
rm "$made/fleet"
echo "echo fleet 2.0.0" >"$made/fleet"
pack fleet-2.0.0-macos-arm64
refuses "does not contain Fleet" "another program"
program 1.9.0 macos-arm64 >"$made/fleet"
pack fleet-2.0.0-macos-arm64
refuses "does not start here" "a program that says another version"

head -c 100000 /dev/zero >>"$made/fleet"
pack fleet-2.0.0-macos-arm64
! full || fail "no room for the program: not refused"
says "could not be unpacked"
grep -qi "too large\|wrote only\|write" "$scratch/said" || fail "it hides what tar says"
[ -z "$(ls -A "$home/.local/bin")" ] || fail "no room for the program: something was left behind"

# Only the program is unpacked, wherever the rest wants to go.
fresh
echo planted >"$scratch/made/planted"
pack -P fleet-2.0.0-macos-arm64 "../made/planted" "$scratch/made/planted"
rm "$scratch/made/planted"
installs 2.0.0 "an archive with paths that lead out"
[ ! -e "$scratch/made/planted" ] || fail "a file was unpacked outside its folder"

fresh
echo "touch '$scratch/stranger'" >"$home/.local/bin/fleet"
chmod +x "$home/.local/bin/fleet"
refuses "is not a program of Fleet Core" "a fleet of somebody else"
[ ! -e "$scratch/stranger" ] || fail "the fleet of somebody else was started"
rm "$home/.local/bin/fleet"
program 1.0.0 macos-arm64 >"$home/fleet"
ln -s ../../fleet "$home/.local/bin/fleet"
refuses "is not a program of Fleet Core" "a link, even to Fleet Core"
rm "$home/fleet"
refuses "is not a program of Fleet Core" "a link to nothing"
rm "$home/.local/bin/fleet"
mkdir "$home/.local/bin/fleet"
refuses "is not a program of Fleet Core" "a folder"

fresh
rm -r "$home/.local"
chmod 500 "$home"
refuses "cannot be made" "a home folder that cannot be written"
chmod 700 "$home"
mkdir -p "$home/.local/bin"
chmod 500 "$home/.local/bin"
refuses "cannot be written" "a program folder that cannot be written"
chmod 700 "$home/.local/bin"

# --- What stops halfway ---

fresh
rm -r "$home/.local"
text=$(cat "$install") part=
while IFS= read -r next; do
  # At the end of a line, and in the middle of the next one.
  for cut in "$part" "$part${next:0:3}"; do
    [ "$cut" != "$text" ] || continue
    HOME=$home PATH=$bin:/usr/bin:/bin sh <<<"$cut" >/dev/null 2>&1 || :
  done
  part+=$next$'\n'
done <<<"$text"
[ -z "$(ls -A "$home")" ] || fail "a part of install.sh does something"

# A server that goes silent. Only the 30 seconds are made 1 here, and curl gets http.
cat >"$scratch/silent" <<'TEXT'
use IO::Socket::INET;
my $server = IO::Socket::INET->new(LocalAddr => "127.0.0.1", Listen => 1) or die;
open my $port, ">", "$ARGV[0].new"; print $port $server->sockport; close $port;
rename "$ARGV[0].new", $ARGV[0];
alarm 20;
my $client = $server->accept; <$client>;
print $client "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabc"; $client->flush;
sleep 20;
TEXT
perl "$scratch/silent" "$scratch/port" &
server=$!
until [ -s "$scratch/port" ]; do kill -0 "$server" && sleep 0.1; done
cat >"$bin/curl" <<TEXT
#!/usr/bin/env bash
case \$* in *tar.gz)
  set -- "\${@/#=file/=http}"
  set -- "\${@/#30/1}"
  set -- "\${@/#file:*/http://127.0.0.1:$(cat "$scratch/port")/}" --noproxy '*' ;;
esac
exec /usr/bin/curl "\$@"
TEXT
chmod +x "$bin/curl"
fresh
refuses "could not be downloaded" "a server that goes silent"
says "too slow"
kill "$server"
wait "$server" 2>/dev/null || :
rm "$bin/curl"

# A download that never ends. Ctrl-C goes to everything in the terminal, so this does too.
rm "$file" && mkfifo "$file"
set -m
for signal in HUP:129 INT:130 TERM:143; do
  {
    # With a trap, this waits for install.sh and passes on how that ended.
    trap : HUP INT TERM
    status=0
    run || status=$?
    # If nothing was downloaded, the line below would wait forever.
    : <>"$file"
    exit "$status"
  } &
  job=$!
  # Waits until curl has opened the file.
  exec 3>"$file"
  [ -n "$(ls -A "$home/.local/bin")" ] || fail "nothing was going on yet"
  kill -s "${signal%:*}" -- "-$job"
  # Ends the download for whoever is still there. That is so if this test itself was
  # started with &, because Ctrl-C is ignored then.
  exec 3>&-
  status=0
  wait "$job" 2>/dev/null || status=$?
  [ "$status" = "${signal#*:}" ] || fail "$signal: it ended with $status"
  [ -z "$(ls -A "$home/.local/bin")" ] || fail "$signal: something was left behind"
  count=$((count + 1))
done
set +m

echo "install-test: $count cases ended as they should, and what was refused or stopped left nothing behind"
