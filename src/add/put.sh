# How 'fleet add' puts Fleet on the other computer. It uses functions of look.sh. $size
# bytes come after it said 'ready', and not before that: some shells read more of their
# input than one line. $sum is their checksum, $new what that Fleet has to say about its
# version, and $old what the one that is there says, or nothing. $was_boot and $was_id are
# the $boot and the ID of the installation that somebody said yes to.
put() {
    export PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C
    unset CDPATH
    umask 022
    copy=
    trap '[ -z "$copy" ] || rm -f "$copy"' EXIT
    trap 'exit 1' HUP INT PIPE TERM
    find_state
    [ "$boot" = "$was_boot" ] || stop other
    [ -z "$was_id" ] || [ "$(installation)" = "$was_id" ] || stop other
    [ -z "$(open_folder)" ] || stop open
    folder=${fleet%/*}
    mkdir -p "$folder" 2>/dev/null || stop folder
    # What a copy that was killed left behind. One that goes on is not this old.
    any='[A-Za-z0-9]'
    find "$folder/." -name . -o -type d -prune -o -type f -user "$(id -u)" -mmin +60 \
        -name ".fleet-add.$any$any$any$any$any$any" -exec rm -f {} + 2>/dev/null
    # In the same folder, so that the last step is one rename.
    copy=$(mktemp "$folder/.fleet-add.XXXXXX" 2>/dev/null) || stop folder
    tell ready
    head -c "$size" >"$copy" 2>/dev/null
    [ "$(checksum "$copy")" = "$sum" ] || stop damaged
    chmod 755 "$copy"
    [ "$("$copy" version --json </dev/null 2>/dev/null)" = "$new" ] || stop start
    ! is_managed "$fleet" || stop changed
    if [ -n "$old" ]; then
        is_ours "$fleet" && [ "$("$fleet" version --json </dev/null 2>/dev/null)" = "$old" ] || stop changed
        mv -f "$copy" "$fleet" 2>/dev/null || stop folder
        copy=
    else
        # This replaces nothing, also not what came there a moment ago.
        [ ! -d "$fleet" ] && ln "$copy" "$fleet" 2>/dev/null || stop changed
    fi
    tell done
}

tell() {
    printf '\n%s\n%s\n' "$marker" "$1"
}

stop() {
    tell "$1"
    exit 1
}

checksum() {
    if command -v sha256sum >/dev/null; then sha256sum <"$1"; else shasum -a 256 <"$1"; fi | cut -d ' ' -f 1
}
