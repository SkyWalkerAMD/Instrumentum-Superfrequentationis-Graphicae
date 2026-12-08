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
cat "$src/isg.te" "$src/v02-nss.inc" > "$tmp/isg.te"
checkmodule -M -m -o "$tmp/isg.mod" "$tmp/isg.te"
semodule_package -o "$tmp/isg.pp" -m "$tmp/isg.mod" -f "$src/isg.fc"
{ printf '%s\n' 'module isg_v02_nss 1.0;' 'require { class dir search; }'; cat "$src/v02-nss.inc"; } > "$tmp/isg_v02_nss.te"
checkmodule -M -m -o "$tmp/isg_v02_nss.mod" "$tmp/isg_v02_nss.te"
semodule_package -o "$tmp/isg_v02_nss.pp" -m "$tmp/isg_v02_nss.mod"
digest=$(sha256sum -- "$tmp/isg_v02_nss.pp")
sed "s/^expected_sha=UNBUILT\$/expected_sha=${digest%% *}/" "$src/v02-nss.sh" > "$tmp/v02-nss.sh"
chmod 0755 "$tmp/v02-nss.sh"
chmod 0644 "$tmp/isg.pp" "$tmp/isg_v02_nss.pp"
mv -f -- "$tmp/isg.pp" "$out/isg.pp"
mv -f -- "$tmp/isg_v02_nss.pp" "$out/isg_v02_nss.pp"
mv -f -- "$tmp/v02-nss.sh" "$out/v02-nss.sh"
