#!/bin/sh
# Installs Fleet, or brings it up to date, for the user who runs it:
#
#   curl -fsSL https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh | sh
#
# It puts one file at ~/.local/bin/fleet, and adds one line to the startup file of
# your shell if new windows would not find it there. If anything is wrong, it stops
# and changes nothing. More in docs/verify.md.
#
# FLEET_INSTALL_NO_PATH=1   leaves the startup file alone
# FLEET_INSTALL_FROM=URL    takes the files from another https:// or file:// folder

set -eu

docs=https://github.com/WesleySmits/fleet-core/blob/main/docs/verify.md

# Nothing runs before the last line, so half a download does nothing.
main() {
    from=${FLEET_INSTALL_FROM:-https://github.com/WesleySmits/fleet-core/releases/latest/download}
    case $from in
    https://*) scheme='=https' ;;
    file://*) scheme='=file' ;;
    *) stop "FLEET_INSTALL_FROM has to start with https:// or file://." ;;
    esac
    # With sudo, files of another user would come in this home folder. -O and -ef are not
    # in POSIX, but every sh of these systems has them.
    [ -O "${HOME:-}" ] && { [ "$(id -u)" -ne 0 ] || [ -z "${SUDO_USER:-}" ]; } ||
        stop "Run this as yourself, without sudo, and with your own home folder."
    platform=$(platform)
    [ -n "$platform" ] ||
        stop "It runs on Macs with Apple Silicon, and on 64-bit Intel or AMD computers with a Linux that has glibc. This is $(uname -sm)."

    bin=$HOME/.local/bin
    program=$bin/fleet
    scratch=''
    trap '[ -z "$scratch" ] || rm -rf "$scratch"' EXIT
    trap 'exit 129' HUP
    trap 'exit 130' INT
    trap 'exit 143' TERM
    mkdir -p "$bin" 2>/dev/null || stop "$bin cannot be made."
    # In the same folder, so that the last step is one rename.
    scratch=$(mktemp -d "$bin/.fleet-install.XXXXXX" 2>/dev/null) || stop "$bin cannot be written."

    download SHA256SUMS
    # One line for this system, with a name that cannot be a path.
    line=$(grep -E "^[0-9a-f]{64}  fleet-[0-9][0-9A-Za-z.+-]*-$platform\.tar\.gz\$" "$scratch/SHA256SUMS") || line=''
    [ "$(printf '%s\n' "$line" | wc -l)" -eq 1 ] && [ -n "$line" ] ||
        stop "SHA256SUMS does not name one file for $platform."
    file=${line#*  }
    folder=${file%.tar.gz}
    version=${folder#fleet-}
    version=${version%"-$platform"}
    echo "Downloading $file"
    download "$file"
    [ "$(checksum "$scratch/$file")" = "${line%% *}" ] ||
        stop "$file is not the file that its checksum was made from. Try again later."

    # To standard output, so that nothing in the archive can choose where it is written.
    tar -xzOf "$scratch/$file" "$folder/fleet" >"$scratch/fleet" || stop "$file could not be unpacked."
    is_ours "$scratch/fleet" || stop "$file does not contain Fleet."
    chmod 755 "$scratch/fleet"
    case $("$scratch/fleet" version) in
    "fleet $version ("*" $platform)") ;;
    *) stop "The program does not start here. Which systems it needs: $docs" ;;
    esac

    if [ -h "$program" ] || { [ -e "$program" ] && ! is_ours "$program"; }; then
        stop "$program is already there and is not a program of Fleet Core. Move it away and try again."
    fi
    mv -f "$scratch/fleet" "$program" || stop "$program cannot be written."
    echo "Installed Fleet $version at $program"
    say_next
}

stop() {
    echo "Fleet was not installed. $1" >&2
    exit 1
}

platform() {
    case $(uname -sm) in
    "Darwin arm64") echo macos-arm64 ;;
    # A terminal that runs under Rosetta says that this is an Intel Mac.
    "Darwin x86_64") [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" != 1 ] || echo macos-arm64 ;;
    "Linux x86_64") ! getconf GNU_LIBC_VERSION >/dev/null 2>&1 || echo linux-x86_64 ;;
    esac
}

# Gives up after half a minute without a byte.
download() {
    curl -fsSL --proto "$scheme" --connect-timeout 20 --speed-limit 1 --speed-time 30 -o "$scratch/$1" "$from/$1" ||
        stop "$from/$1 could not be downloaded."
}

checksum() {
    if command -v sha256sum >/dev/null; then sha256sum <"$1"; else shasum -a 256 <"$1"; fi | cut -d ' ' -f 1
}

# Every program of Fleet Core has this name of a document in it. Others are named
# fleet too, and an unknown program must not be started to find out.
is_ours() {
    [ -f "$1" ] && LC_ALL=C grep -aqF 'fleet.run-report' "$1" 2>/dev/null
}

# At most two lines. The PATH of this process says little about that of a new window:
# a program that started this can have its own.
say_next() {
    line='export PATH="$HOME/.local/bin:$PATH"'
    startup=$(startup_file)
    case ${SHELL:-} in
    */fish) how="type: fish_add_path ~/.local/bin" ;;
    */zsh | */bash) how="add this line to ${startup:-the startup file of your shell}: $line" ;;
    *) how="add ~/.local/bin to PATH in the startup file of your shell" ;;
    esac
    found=$(command -v fleet) || found=''
    next='~/.local/bin/fleet share'
    if [ "$found" -ef "$program" ]; then
        has_line || echo "If a new window does not find it, $how"
        next='fleet share'
    elif [ -n "$found" ]; then
        echo "Typing fleet starts another program, which comes first in PATH: $found"
    elif has_line || { can_add_line && add_line; }; then
        echo "New windows find it, because of a line in $startup. In this window, type first: $line"
        next='fleet share'
    elif can_add_line; then
        echo "Adding a line to $startup went wrong. Look at the end of that file. This has to be there: $line"
    else
        echo "New windows do not find it yet, and no startup file was changed. To change that, $how"
    fi
    echo "Type next: $next"
}

# The file that the shell of the user reads for every new terminal window. Nothing if
# that is not known.
startup_file() {
    case ${SHELL:-} in
    */zsh)
        # Without export, only zsh itself knows which folder .zshenv chooses.
        [ -z "${ZDOTDIR:-}" ] && grep -qs ZDOTDIR "$HOME/.zshenv" || echo "${ZDOTDIR:-$HOME}/.zshrc"
        ;;
    */bash)
        # A Mac opens login shells. Those read only the first of these that is there.
        if [ "$platform" = macos-arm64 ]; then
            for name in .bash_profile .bash_login .profile; do
                [ ! -e "$HOME/$name" ] && [ ! -h "$HOME/$name" ] || break
                name=.bash_profile
            done
            echo "$HOME/$name"
        else
            echo "$HOME/.bashrc"
        fi
        ;;
    esac
}

has_line() {
    [ -n "$startup" ] && grep -v '^[[:space:]]*#' "$startup" 2>/dev/null | grep -qF "$line"
}

# A link often leads into a repository with settings, which is not ours to change.
can_add_line() {
    [ -z "${FLEET_INSTALL_NO_PATH:-}" ] && [ -n "$startup" ] && [ ! -h "$startup" ] &&
        { true >>"$startup"; } 2>/dev/null
}

add_line() {
    { [ -z "$(tail -c 1 "$startup")" ] || echo >>"$startup"; } &&
        echo "$line # added by Fleet Core" >>"$startup"
}

main
