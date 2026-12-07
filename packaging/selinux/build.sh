#!/bin/sh
set -eu
if [ "$#" -ne 1 ]; then
    echo "Usage: $0 OUTPUT_DIRECTORY" >&2
    exit 2
fi
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p -- "$1"
out=$(CDPATH= cd -- "$1" && pwd)
tmp=$(mktemp -d "$out/.isg-policy.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
# EL8 checkmodule selects its native module version; build release policy there.
checkmodule -M -m -o "$tmp/isg.mod" "$src/isg.te"
semodule_package -o "$tmp/isg.pp" -m "$tmp/isg.mod" -f "$src/isg.fc"
chmod 0644 "$tmp/isg.pp"
mv -f -- "$tmp/isg.pp" "$out/isg.pp"
