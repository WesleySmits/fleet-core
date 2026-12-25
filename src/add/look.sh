# What 'fleet add' reads on the other computer. It changes nothing there. After a line with
# $marker, every answer is a name, '=', a value and a zero byte. The arguments are four words
# for each product: its name, its folder, its skills folder and its instruction file.
look() {
    export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
    unset CDPATH
    printf '\n%s\n' "$marker"
    home=$(cd "$HOME" && pwd -P) || home=
    say home "$home"
    say user "$(id -un)"
    say node "$(uname -n)"
    find_state
    say boot "$boot"
    case $(uname -sm) in
    # A shell that runs under Rosetta says that this is an Intel Mac.
    "Darwin x86_64" | "Darwin arm64")
        [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = 1 ] && say platform macos-arm64
        say name "$(scutil --get ComputerName 2>/dev/null || uname -n)"
        say model "$(sysctl -n hw.model)"
        say system "macOS $(sw_vers -productVersion)"
        ;;
    *)
        [ "$(uname -sm)" = "Linux x86_64" ] && say platform linux-x86_64
        say name "$(uname -n)"
        say model "$(cat /sys/devices/virtual/dmi/id/product_name 2>/dev/null)"
        say system "$(sed -n 's/^PRETTY_NAME="\{0,1\}\([^"]*\)"\{0,1\}$/\1/p' /etc/os-release 2>/dev/null)"
        ;;
    esac
    say kind "$(uname -sm)"

    # Not the secret that is in there too.
    if [ -e "$state/pairing.json" ]; then
        say paired "$(field pairing.json id '[0-9a-f]\{32\}')"
        say controller "$(field pairing.json controller '[a-z0-9-]*')"
    fi
    say installation "$(installation)"
    say target "$(field identity.json target '[a-z0-9-]*')"
    say owner "$(field identity.json owner '[a-z0-9-]*')"

    fleet=${fleet:-$home/.local/bin/fleet}
    say path "$fleet"
    if is_ours "$fleet"; then
        say fleet "$("$fleet" version --json </dev/null 2>/dev/null | head -c 2000)"
    elif [ -e "$fleet" ] || [ -h "$fleet" ]; then
        say foreign yes
    fi
    ! is_managed "$fleet" || say managed yes
    say open "$(open_folder)"

    while [ $# -ge 4 ]; do
        if [ -d "$home/$2" ]; then
            say product "$1"
            say skills "$(real "$home/$3")"
            [ -z "$4" ] || say file "$(real "$home/${4%/*}")/${4##*/}"
        fi
        shift 4
    done
    say end yes
}

# $state is the folder where Fleet keeps what it knows. $boot is another one each time that
# the computer starts.
find_state() {
    if [ "$(uname -s)" = Darwin ]; then
        boot=$(sysctl -n kern.bootsessionuuid)
        state="$HOME/Library/Application Support/fleet"
    else
        boot=$(cat /proc/sys/kernel/random/boot_id 2>/dev/null)
        case ${XDG_STATE_HOME:-} in
        /*) state=$XDG_STATE_HOME/fleet ;;
        *) state=$HOME/.local/state/fleet ;;
        esac
    fi
    state=${FLEET_HOME:-$state}
}

installation() {
    field identity.json instance '[0-9a-f]\{32\}'
}

say() {
    printf '%s=%s\0' "$1" "$2"
}

# The value of a field in a document of Fleet, if it looks like this.
field() {
    head -c 1000000 "$state/$1" 2>/dev/null | sed -n 's/.*"'"$2"'":"\('"$3"'\)".*/\1/p'
}

# Every program of Fleet Core has this name of a document in it. An unknown program must
# not be started to find out.
is_ours() {
    [ -f "$1" ] && grep -aqF fleet.run-report "$1" 2>/dev/null
}

# Something else decides what is at this place: a symbolic link leads away from it, or the
# file is of another user.
is_managed() {
    [ -h "$1" ] || { [ -e "$1" ] && [ ! -O "$1" ]; } || [ "$(real "${1%/*}")" != "${1%/*}" ]
}

# The first of the home folder, .local and the folder of Fleet that somebody else can write in.
open_folder() {
    for folder in "${fleet%/*/*/*}" "${fleet%/*/*}" "${fleet%/*}"; do
        ! is_open "$folder" || { printf %s "$folder" && return; }
    done
}

# On Linux a user often has a group of the same name with nobody else in it. That one may
# write.
is_open() {
    # The rights, a count, the user and the group.
    set -- $(ls -ldn "$1/" 2>/dev/null)
    case ${3:-0} in
    0 | "$(id -u)") ;;
    *) return 0 ;;
    esac
    case ${1:-} in
    ????????w*) return 0 ;;
    ?????w*) [ "$(id -gn)" != "$(id -un)" ] || [ "$4" != "$(id -g)" ] ;;
    *) return 1 ;;
    esac
}

# The path without symbolic links, also of a folder that does not exist yet.
real() {
    above=$1
    rest=
    until found=$(cd "$above" 2>/dev/null && pwd -P); do
        rest=/${above##*/}$rest
        above=${above%/*}
        above=${above:-/}
    done
    printf '%s%s' "${found%/}" "$rest"
}
