#!/usr/bin/env bash
# Fetch the guest's test tools once, with Rocky's normal signed repositories.
set -euo pipefail
if [[ $# != 1 ]]; then echo "Usage (Rocky 8): bash scripts/prepare-v2-rpms.sh OUTPUT_DIRECTORY" >&2; exit 2; fi
. /etc/os-release
[[ $ID = rocky && ${VERSION_ID%%.*} = 8 && $(uname -m) = x86_64 ]]
out=$(realpath -m -- "$1")
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
case "$out/" in "$root/"*) echo "Put the RPM cache outside the source tree." >&2; exit 2 ;; esac
mkdir -p -- "$out"
mapfile -t desktop < "$root/scripts/v2-desktop-rpms.txt"
dnf download --resolve --alldeps --arch=x86_64,noarch --downloaddir="$out" \
    binutils diffutils python36 shadow-utils util-linux "${desktop[@]}"
createrepo_c --quiet "$out"
