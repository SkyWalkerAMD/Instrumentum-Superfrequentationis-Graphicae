#!/bin/sh
# Manage the optional NSS compatibility module for the original v0.2 core RPM.
set -eu
export LC_ALL=C
umask 077
name=isg_v02_nss
expected_sha=UNBUILT
state=/var/lib/isg-v02-nss
receipt=$state/$name.pp
fail() { printf '%s\n' "$*" >&2; exit 1; }
[ "$(id -u)" = 0 ] || fail 'The SELinux policy store requires root.'
case "${1:-}:$#" in
    install:2) [ "${2##*/}" = "$name.pp" ] && [ -f "$2" ] || fail "Expected $name.pp from the verified core RPM." ;;
    remove:1) ;;
    *) fail 'Usage: sh v02-nss.sh install /path/isg_v02_nss.pp | remove' ;;
esac

# Serialize this helper without leaving a lock file or touching the policy store.
exec 9</var/lib/selinux/targeted
flock -x 9
priorities() {
    inventory=$(semodule -s targeted -lfull) || return 1
    printf '%s\n' "$inventory" | awk -v name="$name" '$2 == name { print $1 }'
}
levels=$(priorities)
if [ "$1" = install ]; then
    [ -z "$levels" ] || fail "$name already exists at priority $levels; leaving the site module in place."
    mkdir -m 0700 -- "$state" || fail "The ownership directory $state already exists or is unavailable."
    if ! install -m 0600 -- "$2" "$receipt" || ! digest=$(sha256sum -- "$receipt") || [ "${digest%% *}" != "$expected_sha" ]; then
        rm -f -- "$receipt"
        rmdir -- "$state"
        fail 'The protected copy does not match the build-pinned compatibility payload.'
    fi
    if ! semodule -s targeted -X 210 -i "$receipt"; then
        levels=$(priorities)
        if [ -z "$levels" ]; then rm -- "$receipt"; rmdir -- "$state"; fi
        exit 1
    fi
    [ "$(priorities)" = 210 ] || fail 'Unexpected module priorities after installation.'
    printf 'Installed %s at priority 210.\n' "$name"
    exit 0
fi

[ "$levels" = 210 ] || fail "Expected only priority 210 for $name. Found '$levels'."
[ -d "$state" ] && [ ! -L "$state" ] && [ "$(stat -c '%u:%a' -- "$state")" = 0:700 ] || fail 'Missing protected ownership directory.'
[ -f "$receipt" ] && [ ! -L "$receipt" ] && [ "$(stat -c '%u:%a' -- "$receipt")" = 0:600 ] || fail 'Missing protected original module.'
compare=$(mktemp -d -- "$state/check.XXXXXXXX")
cleanup() { rm -f -- "$compare/$name.pp"; rmdir -- "$compare"; }
trap cleanup EXIT
(cd -- "$compare" && semodule -s targeted -X 210 -H -E "$name")
cmp -s -- "$compare/$name.pp" "$receipt" || fail 'The installed module differs from the recorded original; leaving it in place.'
semodule -s targeted -X 210 -r "$name"
[ -z "$(priorities)" ] || fail 'Unexpected module record after removal.'
cleanup
trap - EXIT
rm -- "$receipt"
rmdir -- "$state"
printf 'Removed the recorded %s module.\n' "$name"
