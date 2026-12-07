#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
umask 022

if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage: bash packaging/deb/build.sh RELEASE_DIRECTORY OUTPUT_DIRECTORY [UPSTREAM_VERSION]" >&2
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
version="$version-1"
dpkg --validate-version "$version"
if [[ $(dpkg --print-architecture) != amd64 ]]; then echo "Build on Ubuntu amd64." >&2; exit 1; fi
bash "$root/scripts/check-elf.sh" "$bindir"

# Jammy installs these files in /lib. Noble and Resolute use /usr/lib.
unit=$(dpkg-query -L systemd | awk '/^\/(usr\/)?lib\/systemd\/system\/basic\.target$/')
rule=$(dpkg-query -L udev | awk '/^\/(usr\/)?lib\/udev\/rules\.d\/50-udev-default\.rules$/')
case "$unit" in /lib/systemd/system/basic.target|/usr/lib/systemd/system/basic.target) ;; *) echo "Install the systemd package on the build host." >&2; exit 1 ;; esac
case "$rule" in /lib/udev/rules.d/50-udev-default.rules|/usr/lib/udev/rules.d/50-udev-default.rules) ;; *) echo "Install the udev package on the build host." >&2; exit 1 ;; esac

mkdir -p -- "$out"
work=$(mktemp -d -- "$out/.isg-deb.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage="$work/pkg"
install -dm0755 -- "$stage/DEBIAN" "$stage/usr/bin" "$stage/usr/sbin" \
    "$stage${unit%/*}" "$stage${rule%/*}" "$stage/usr/share/doc/isg"
install -m0755 -- "$bindir/isgd" "$stage/usr/sbin/"
install -m0755 -- "$bindir/isgctl" "$bindir/isg-sim" "$stage/usr/bin/"
install -m0644 -- "$root/packaging/systemd/isgd.service" "$root/packaging/systemd/isg-sim.service" "$stage${unit%/*}/"
install -m0644 -- "$root/packaging/udev/70-isg.rules" "$stage${rule%/*}/"
install -Dm0644 -- "$root/packaging/systemd/sim.conf" "$stage/usr/share/isg/sim.conf"
install -m0644 -- "$root/packaging/systemd/sim.conf" "$stage/usr/share/doc/isg/"
install -m0644 -- "$root/LICENSE" "$stage/usr/share/doc/isg/copyright"
install -m0755 -- "$root"/packaging/deb/{postinst,prerm,postrm} "$stage/DEBIAN/"

maintainer="${DEBFULLNAME:-ISG contributors} <${DEBEMAIL:-root@localhost}>"
if [[ $maintainer == *$'\n'* || $maintainer == *$'\r'* ]]; then
    echo "Invalid Debian maintainer field." >&2
    exit 2
fi
installed_size=$(du -sk --exclude=DEBIAN -- "$stage" | cut -f1)
cat > "$stage/DEBIAN/control" <<EOF
Package: isg
Version: $version
Section: admin
Priority: optional
Architecture: amd64
Maintainer: $maintainer
Depends: libc6 (>= 2.28), libgcc-s1, adduser, init-system-helpers (>= 1.56), systemd, udev
Installed-Size: $installed_size
Description: ISG headless GPU control and telemetry
 Includes the ISG daemon, command-line client and independent simulator.
EOF
(cd -- "$stage" && find . -type f ! -path './DEBIAN/*' -printf '%P\0' |
    sort -z | xargs -0 -r md5sum > DEBIAN/md5sums)
filename="isg_${version}_amd64.deb"
dpkg-deb --root-owner-group -Zxz --build "$stage" "$work/$filename"
dpkg-deb --info "$work/$filename" >/dev/null
mv -fT -- "$work/$filename" "$out/$filename"
printf 'DEB: %s/%s\n' "$out" "$filename"
