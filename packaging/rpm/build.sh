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
. /etc/os-release
if [[ $ID != rocky || ${VERSION_ID%%.*} != 8 || $(uname -m) != x86_64 || $(rpm --eval '%{?dist}') != .el8 ]]; then
    echo "Build release RPMs on Rocky Linux 8 x86_64 with its native RPM macros." >&2
    exit 1
fi
bash "$root/scripts/check-elf.sh" "$bindir"

mkdir -p -- "$out"
# Keep paths expanded by RPM macros independent of the user's output filename.
work=$(mktemp -d -- "${TMPDIR:-/tmp}/isg-rpm.XXXXXXXX")
staged=
trap 'rm -rf -- "$work"; if [[ -n $staged ]]; then rm -rf -- "$staged"; fi' EXIT
payload="$work/isg-$version"
mkdir -p -- "$work"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,tmp} \
    "$payload"/{bin,desktop,examples,licenses,scripts,selinux,systemd,udev}
install -m 0755 -- "$bindir"/{isgd,isgctl,isg-sim,isg-gui,isg-compute-worker} "$payload/bin/"
install -m 0644 -- "$bindir"/{BUILD-INFO,SHA256SUMS} "$payload/bin/"
install -m 0644 -- "$root"/scripts/{check-elf.sh,inspect-elf.py,check-systemd-units.py,check-udev-rules.py} "$payload/scripts/"
install -m 0644 -- "$root"/packaging/desktop/{check.py,isg-gui.desktop,isg-gui.svg,io.github.skywalkeramd.isg.metainfo.xml} "$payload/desktop/"
install -m 0644 -- "$root"/packaging/selinux/{build.sh,isg.te,isg.fc,isg.if,v02-nss.inc,v02-nss.sh} "$payload/selinux/"
install -m 0644 -- "$root"/packaging/systemd/{isgd.service,isg-sim.service,isg-compute.socket,isg-compute@.service,sim.conf,compute-video-group.conf} "$payload/systemd/"
install -m 0644 -- "$root/docs/examples/sim-v04.sh" "$payload/examples/"
install -m 0644 -- "$root/packaging/udev/70-isg.rules" "$payload/udev/"
install -m 0644 -- "$root"/licenses/{CORE-NOTICES,GUI-NOTICES,RUST-LIBRARY-NOTICES}.txt "$payload/licenses/"
install -m 0644 -- "$root/licenses/wayland-blur.xml" "$payload/licenses/"
install -m 0644 -- "$root/LICENSE" "$payload/"
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -cf "$work/SOURCES/isg-$version.tar" -C "$work" "isg-$version"
install -m 0644 -- "$root/packaging/rpm/isg.spec" "$work/SPECS/"
rpmbuild -bb --define "_topdir $work" --define "_tmppath $work/tmp" --define "_buildhost isg-build" \
    --define "isg_version $version" "$work/SPECS/isg.spec"
shopt -s nullglob
packages=("$work"/RPMS/*/*.rpm)
core="isg-$version-1.el8.x86_64.rpm"
gui="isg-gui-$version-1.el8.x86_64.rpm"
rpms="$work/RPMS/x86_64"
if [[ ${#packages[@]} -ne 2 || ! -f $rpms/$core || ! -f $rpms/$gui ]]; then
    echo "Expected exactly the EL8 x86_64 isg and isg-gui RPMs." >&2
    exit 1
fi
rpm -K --nosignature -- "$rpms/$core" "$rpms/$gui"
python3 -B "$root/scripts/check-package-split.py" rpm "$rpms/$core" "$rpms/$gui"
staged=$(mktemp -d -- "$out/.isg-rpm.XXXXXXXX")
install -m 0644 -- "$rpms/$core" "$rpms/$gui" "$staged/"
# Concurrent builds may share an output directory. Stage both complete files
# there first; restore the previous core if replacing the GUI fails.
exec 9<"$out"
flock -x 9
for name in "$core" "$gui"; do
    if [[ -e $out/$name && ! -f $out/$name ]]; then
        echo "RPM destination is not a file: $out/$name" >&2
        exit 1
    fi
done
if [[ -e $out/$core || -L $out/$core ]]; then
    cp -a --reflink=auto -- "$out/$core" "$staged/previous-core"
fi
mv -fT -- "$staged/$core" "$out/$core"
if ! mv -fT -- "$staged/$gui" "$out/$gui"; then
    if [[ -e $staged/previous-core || -L $staged/previous-core ]]; then
        mv -fT -- "$staged/previous-core" "$out/$core"
    else
        rm -f -- "$out/$core"
    fi
    exit 1
fi
printf 'RPM: %s/%s\n' "$out" "$core" "$out" "$gui"
