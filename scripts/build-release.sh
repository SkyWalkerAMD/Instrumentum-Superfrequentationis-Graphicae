#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 022

if [[ $# != 1 ]]; then
    echo "Usage: bash scripts/build-release.sh OUTPUT_DIRECTORY" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
out=$(realpath -m -- "$1")
case "$out/" in "$root/"*) echo "Put release outputs outside the source tree." >&2; exit 2 ;; esac
. /etc/os-release
target=x86_64-unknown-linux-gnu
glibc=$(getconf GNU_LIBC_VERSION)
host=$(rustc -vV | sed -n 's/^host: //p')
if [[ $ID != rocky || ${VERSION_ID%%.*} != 8 || $glibc != "glibc 2.28" ||
      $(uname -sm) != "Linux x86_64" || $host != "$target" ]]; then
    echo "Release builds require native Rocky 8 x86_64, glibc 2.28 and a matching rustc host." >&2
    exit 1
fi

mkdir -p -- "$(dirname -- "$out")"
stage=$(mktemp -d -- "$(dirname -- "$out")/.isg-release.XXXXXXXX")
# Only these two directories, created by this invocation, are disposable.
work=$(mktemp -d -- "$(dirname -- "$out")/.isg-build.XXXXXXXX")
trap 'rm -rf -- "$work" "$stage"' EXIT
cache=$(realpath -m -- "${CARGO_TARGET_DIR:-$work/target}")
case "$cache/" in "$root/"*) echo "Put CARGO_TARGET_DIR outside the source tree." >&2; exit 2 ;; esac

rustflags="-Ctarget-cpu=x86-64-v2 -Clinker=/usr/bin/gcc -Clink-arg=-Wl,--build-id=sha1"
# EL8's system GCC accepts the original x86-64 baseline on all supported CPUs.
cflags="-march=x86-64 -mtune=generic"
clean_env=("PATH=$PATH" "HOME=$HOME" "LC_ALL=C" "TMPDIR=$work" "TMP=$work" "TEMP=$work")
for name in CARGO_HOME RUSTUP_HOME RUSTUP_TOOLCHAIN CARGO_NET_OFFLINE CARGO_BUILD_JOBS \
            http_proxy https_proxy no_proxy HTTP_PROXY HTTPS_PROXY NO_PROXY \
            SSL_CERT_FILE CARGO_HTTP_CAINFO; do
    if [[ -v $name ]]; then clean_env+=("$name=${!name}"); fi
done
cd -- "$root"
rust_inputs=$(python3 -B scripts/rust_inputs.py "$root")
recipe=$(python3 -B scripts/rust_inputs.py --release-recipe "$root")
# Cargo does not fingerprint the contents of RUSTC_WRAPPER. Never reuse
# artifacts produced before a compiler path-remapping or linker recipe change.
build="$cache/$recipe/$rust_inputs"
registry=$(realpath -m -- "${CARGO_HOME:-$HOME/.cargo}")
if [[ -L $build ]]; then echo "Per-input Cargo cache must be a directory, not a link." >&2; exit 2; fi
env -i "${clean_env[@]}" \
    SOURCE_DATE_EPOCH=1796601600 CARGO_INCREMENTAL=0 RUSTC_WRAPPER="$root/scripts/release-rustc.sh" \
    ISG_RELEASE_SOURCE="$root" ISG_RELEASE_CARGO="$registry" ISG_RELEASE_TARGET="$build" ISG_RELEASE_TMP="$work" \
    RUSTFLAGS="$rustflags" CC=/usr/bin/gcc CXX=/usr/bin/g++ \
    CFLAGS="$cflags" CXXFLAGS="$cflags" CARGO_TARGET_DIR="$build" \
    cargo build --locked --offline --release --workspace --bins --target "$target"
after_build=$(python3 -B scripts/rust_inputs.py "$root")
after_recipe=$(python3 -B scripts/rust_inputs.py --release-recipe "$root")
if [[ $rust_inputs != "$after_build" || $recipe != "$after_recipe" ]]; then
    echo "Release inputs changed during cargo build. Start a fresh release build." >&2
    exit 1
fi

binaries=(isgd isgctl isg-sim isg-gui isg-compute-worker)
for binary in "${binaries[@]}"; do
    install -m 0755 -- "$build/$target/release/$binary" "$stage/$binary"
    # Resolve the full initial dependency closure with the oldest target loader.
    env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list "$stage/$binary"
done
{
    printf 'format=2\nos=%s\nos_version=%s\nglibc=%s\n' "$ID" "$VERSION_ID" "$glibc"
    printf 'target=%s\nrustflags=%s\ncflags=%s\ncxxflags=%s\n' "$target" "$rustflags" "$cflags" "$cflags"
    printf 'rustc=%s\ncargo=%s\ngcc=%s\n' "$(rustc --version)" "$(cargo --version)" "$(/usr/bin/gcc -dumpfullversion)"
    printf 'cargo_lock_sha256=%s\n' "$(sha256sum Cargo.lock | cut -d' ' -f1)"
    printf 'rust_inputs_sha256=%s\n' "$rust_inputs"
    printf 'source_date_epoch=1796601600\nrelease_recipe_sha256=%s\n' "$recipe"
} > "$stage/BUILD-INFO"
(cd -- "$stage" && sha256sum "${binaries[@]}" BUILD-INFO > SHA256SUMS)
bash "$root/scripts/check-elf.sh" "$stage"
if [[ -f $out/SHA256SUMS ]] && cmp -s -- "$stage/SHA256SUMS" "$out/SHA256SUMS"; then
    bash "$root/scripts/check-elf.sh" "$out"
else
    # rename(2) also accepts an existing empty destination directory.
    chmod 0755 "$stage"
    mv -T -- "$stage" "$out"
fi
printf 'Release bundle: %s\n' "$out"
