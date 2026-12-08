#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

if [[ $# != 1 ]]; then
    echo "Usage: bash scripts/check-elf.sh RELEASE_DIRECTORY" >&2
    exit 2
fi
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
cd -- "$1"
binaries=(isgd isgctl isg-sim isg-gui isg-compute-worker)
for binary in "${binaries[@]}"; do
    if [[ ! -f $binary || -L $binary || ! -x $binary ]]; then
        echo "Missing executable release file: $binary" >&2
        exit 1
    fi
done
for record in BUILD-INFO SHA256SUMS; do
    if [[ ! -f $record || -L $record ]]; then echo "Invalid release file: $record" >&2; exit 1; fi
done
# Compute the fixed package inventory, never follow paths supplied by a checksum file.
sha256sum "${binaries[@]}" BUILD-INFO | diff -u -- SHA256SUMS -
exec python3 -B "$here/inspect-elf.py" "$PWD"
