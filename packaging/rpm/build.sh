#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C TZ=UTC
umask 022

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage: bash packaging/rpm/build.sh RELEASE_DIRECTORY OUTPUT_DIRECTORY [UPSTREAM_VERSION]" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/../.." && pwd -P)
bindir=$(realpath -- "$1")
out=$(realpath -m -- "$2")
case "$out/" in "$root/"*) echo "Put package outputs outside the source tree." >&2; exit 2 ;; esac
version=${3:-$(awk '/^\[workspace.package\]$/{p=1; next} /^\[/{p=0} p && /^version *=/{print $3}' "$root/Cargo.toml" | tr -d '"')}
if [[ ! $version =~ ^[0-9]+([.][0-9]+)+([+~.][a-zA-Z0-9.]+)?$ ]]; then
    echo "Invalid upstream version: $version" >&2
    exit 2
fi
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1796601600}
if [[ ! $SOURCE_DATE_EPOCH =~ ^[0-9]{1,10}$ ]] || (( 10#$SOURCE_DATE_EPOCH > 2147483647 )); then
    echo "SOURCE_DATE_EPOCH must fit the EL8 RPM build-time field." >&2
    exit 2
fi
bash "$root/scripts/check-elf.sh" "$bindir"

mkdir -p -- "$out"
# Keep paths expanded by RPM macros independent of the user's output filename.
work=$(mktemp -d /tmp/isg-rpm.XXXXXXXX)
staged=
trap 'rm -rf -- "$work"; if [[ -n $staged ]]; then rm -f -- "$staged"; fi' EXIT
payload="$work/isg-$version"
mkdir -p -- "$work"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS} \
    "$payload"/{bin,scripts,selinux,systemd,udev}
install -m 0755 -- "$bindir"/{isgd,isgctl,isg-sim} "$payload/bin/"
install -m 0644 -- "$bindir"/{BUILD-INFO,SHA256SUMS} "$payload/bin/"
install -m 0644 -- "$root"/scripts/{check-elf.sh,inspect-elf.py} "$payload/scripts/"
install -m 0644 -- "$root"/packaging/selinux/{build.sh,isg.te,isg.fc,isg.if} "$payload/selinux/"
install -m 0644 -- "$root"/packaging/systemd/{isgd.service,isg-sim.service,sim.conf} "$payload/systemd/"
install -m 0644 -- "$root/packaging/udev/70-isg.rules" "$payload/udev/"
install -m 0644 -- "$root/LICENSE" "$payload/"
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -cf "$work/SOURCES/isg-$version.tar" -C "$work" "isg-$version"
install -m 0644 -- "$root/packaging/rpm/isg.spec" "$work/SPECS/"
rpmbuild -bb --define "_topdir $work" --define "_buildhost isg-build" \
    --define "isg_version $version" "$work/SPECS/isg.spec"
shopt -s nullglob
packages=("$work"/RPMS/x86_64/isg-*.rpm)
if [[ ${#packages[@]} -ne 1 ]]; then
    echo "Expected one x86_64 ISG RPM." >&2
    exit 1
fi
name=${packages[0]##*/}
rpm -K --nosignature -- "${packages[0]}"
staged=$(mktemp -- "$out/.isg-rpm.XXXXXXXX")
install -m 0644 -- "${packages[0]}" "$staged"
mv -fT -- "$staged" "$out/$name"
staged=
printf 'RPM: %s/%s\n' "$out" "$name"
