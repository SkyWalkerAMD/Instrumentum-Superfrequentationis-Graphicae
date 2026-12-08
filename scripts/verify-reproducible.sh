#!/usr/bin/env bash
# Build the same release input under two different source, target and temporary paths.
set -euo pipefail
export LC_ALL=C TZ=UTC
umask 022

if [[ $# != 1 ]]; then
    echo "Usage: bash scripts/verify-reproducible.sh OUTPUT_DIRECTORY" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
out=$(realpath -m -- "$1")
case "$out/" in "$root/"*) echo "Put verified outputs outside the checkout." >&2; exit 2 ;; esac
mkdir -p -- "$(dirname -- "$out")"
work=$(mktemp -d -- "$(dirname -- "$out")/.isg-repro.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT

# Works from the public source tarball as well as a checkout. Both builds use
# this one snapshot, even if the working tree changes during compilation.
tar -C "$root" --exclude=__pycache__ --exclude='*.pyc' -cf "$work/input.tar" \
    .cargo Cargo.toml Cargo.lock crates docs licenses packaging scripts tests LICENSE README.md
names=(isgd isgctl isg-sim isg-gui isg-compute-worker)
for run in first second; do
    tree="$work/$run/source-$run"
    mkdir -p -- "$tree"
    tar -C "$tree" -xf "$work/input.tar"
    # build-release invokes this wrapper directly, including in source copies
    # made on filesystems which have no Unix execute bit.
    chmod 0755 "$tree/scripts/release-rustc.sh"
    mkdir -- "$work/$run/target"
    CARGO_TARGET_DIR="$work/$run/target" bash "$tree/scripts/build-release.sh" "$work/$run/release"
    (cd -- "$work/$run/release" && sha256sum "${names[@]}") > "$work/$run/ELF.sha256"
    printf '%s clean build:\n' "$run"
    cat "$work/$run/ELF.sha256"
    # Only the finished bundle and digest list are needed for the comparison.
    rm -rf -- "$work/$run/target"
done

diff -u -- "$work/first/ELF.sha256" "$work/second/ELF.sha256"
for name in "${names[@]}" BUILD-INFO SHA256SUMS; do
    cmp -- "$work/first/release/$name" "$work/second/release/$name"
done
# Check against the original input as well. A changed checkout cannot publish
# the proof for the snapshot as a proof for its replacement.
bash "$root/scripts/check-elf.sh" "$work/first/release"
if [[ -f $out/SHA256SUMS ]]; then
    cmp -- "$work/first/release/SHA256SUMS" "$out/SHA256SUMS"
    bash "$root/scripts/check-elf.sh" "$out"
else
    mv -T -- "$work/first/release" "$out"
fi
mv -fT -- "$work/first/ELF.sha256" "$out.reproducible.sha256"
printf 'Five byte-identical ELFs verified: %s\n' "$out.reproducible.sha256"
