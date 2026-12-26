#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C TZ=UTC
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
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-1796601600}
[[ $SOURCE_DATE_EPOCH =~ ^[0-9]{1,10}$ ]] || { echo "Invalid SOURCE_DATE_EPOCH." >&2; exit 2; }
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
install_copyright() {
    local dir=$1 notices=$2
    install -dm0755 -- "$dir"
    install -m0644 -- "$notices" "$dir/"
    {
        printf 'Upstream: https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae\nAuthors: ISG contributors\n\n'
        cat -- "$root/LICENSE"
        printf '\n'
        cat -- "$notices"
        printf '\n'
        cat -- "$root/licenses/RUST-LIBRARY-NOTICES.txt"
    } > "$dir/copyright"
    chmod 0644 "$dir/copyright"
}
stage="$work/isg"
gui="$work/isg-gui"
install -dm0755 -- "$stage/DEBIAN" "$stage/usr/bin" "$stage/usr/sbin" \
    "$stage${unit%/*}" "$stage${rule%/*}" "$stage/usr/share/doc/isg"
install -m0755 -- "$bindir/isgd" "$stage/usr/sbin/"
install -m0755 -- "$bindir/isgctl" "$bindir/isg-sim" "$stage/usr/bin/"
install -Dm0755 -- "$bindir/isgctl" "$stage/usr/libexec/isg/plugins/isgctl"
install -Dm0755 -- "$bindir/isg-compute-worker" "$stage/usr/libexec/isg/isg-compute-worker"
install -m0644 -- "$root"/packaging/systemd/{isgd.service,isg-sim.service,isg-compute.socket,isg-compute@.service} "$stage${unit%/*}/"
install -m0644 -- "$root/packaging/udev/70-isg.rules" "$stage${rule%/*}/"
install -Dm0644 -- "$root/packaging/systemd/sim.conf" "$stage/usr/share/isg/sim.conf"
install -Dm0644 -- "$root/packaging/systemd/compute-video-group.conf" "$stage/usr/share/isg/compute-video-group.conf"
install -m0644 -- "$root/packaging/systemd/sim.conf" "$stage/usr/share/doc/isg/"
install -Dm0644 -- "$root/docs/examples/sim-v04.sh" "$stage/usr/share/doc/isg/examples/sim-v04.sh"
python3 -B "$root/scripts/check-systemd-units.py" "$stage${unit%/*}" --video-dropin "$stage/usr/share/isg/compute-video-group.conf"
python3 -B "$root/scripts/check-udev-rules.py" "$stage${rule%/*}/70-isg.rules"
install_copyright "$stage/usr/share/doc/isg" "$root/licenses/CORE-NOTICES.txt"
install -m0644 -- "$root/licenses/RUST-LIBRARY-NOTICES.txt" "$stage/usr/share/doc/isg/"
install -m0755 -- "$root"/packaging/deb/{postinst,prerm,postrm} "$stage/DEBIAN/"
install -dm0755 -- "$gui/DEBIAN"
install -Dm0755 -- "$bindir/isg-gui" "$gui/usr/bin/isg-gui"
install -Dm0644 -- "$root/packaging/desktop/isg-gui.desktop" "$gui/usr/share/applications/isg-gui.desktop"
install -Dm0644 -- "$root/packaging/desktop/isg-gui.svg" "$gui/usr/share/icons/hicolor/scalable/apps/isg-gui.svg"
appstream=io.github.skywalkeramd.isg.metainfo.xml
install -Dm0644 -- "$root/packaging/desktop/$appstream" "$gui/usr/share/metainfo/$appstream"
python3 -B "$root/packaging/desktop/check.py" --installed-root "$gui"
install_copyright "$gui/usr/share/doc/isg-gui" "$root/licenses/GUI-NOTICES.txt"
install -m0644 -- "$root/licenses/wayland-blur.xml" "$gui/usr/share/doc/isg-gui/"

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
Depends: libc6 (>= 2.28), libgcc-s1, passwd, init-system-helpers (>= 1.56), systemd, udev
Suggests: python3
Installed-Size: $installed_size
Description: ISG headless GPU control and telemetry
 Includes the ISG daemon, command-line client, independent simulator,
 private compute worker and confined read-only provider entrypoint.
EOF
# winit/glutin also load X11, Wayland, XKB and GL libraries with dlopen.
installed_size=$(du -sk --exclude=DEBIAN -- "$gui" | cut -f1)
cat > "$gui/DEBIAN/control" <<EOF
Package: isg-gui
Version: $version
Section: utils
Priority: optional
Architecture: amd64
Maintainer: $maintainer
Depends: isg (= $version), libc6 (>= 2.28), libgcc-s1, libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, libegl1, libgl1, hicolor-icon-theme
Installed-Size: $installed_size
Description: ISG GPU monitor and control desktop
 Provides a native X11 and Wayland interface to the local ISG service.
EOF
for name in isg isg-gui; do
    pkg="$work/$name"
    (cd -- "$pkg" && find . -type f ! -path './DEBIAN/*' -printf '%P\0' |
        sort -z | xargs -0 -r md5sum > DEBIAN/md5sums)
    find "$pkg" -depth -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
    filename="${name}_${version}_amd64.deb"
    dpkg-deb --root-owner-group -Zxz --build "$pkg" "$work/$filename"
    dpkg-deb --info "$work/$filename" >/dev/null
done
python3 -B "$root/scripts/check-package-split.py" deb "$work/isg_${version}_amd64.deb" "$work/isg-gui_${version}_amd64.deb"
for name in isg isg-gui; do
    filename="${name}_${version}_amd64.deb"
    mv -fT -- "$work/$filename" "$out/$filename"
    printf 'DEB: %s/%s\n' "$out" "$filename"
done
