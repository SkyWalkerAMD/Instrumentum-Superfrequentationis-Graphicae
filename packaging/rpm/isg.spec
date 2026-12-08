%{!?isg_version:%global isg_version 0.3.0}
%global debug_package %{nil}
%global _build_id_links none
# Shipped EL8 binaries have already passed the common ABI and checksum checks.
%global __brp_strip %{nil}
%global __brp_strip_comment_note %{nil}
# These packages ship executables and a policy module. There is no shared
# library installation or ld.so.conf in their temporary build root.
%global __brp_ldconfig %{nil}
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global unitdir %{_prefix}/lib/systemd/system
%global udevrules %{_prefix}/lib/udev/rules.d
%global policydir %{_datadir}/selinux
%global desktopid isg-gui
%global componentid io.github.skywalkeramd.isg

Name:           isg
Version:        %{isg_version}
Release:        1%{?dist}
Summary:        Headless GPU control and telemetry
# For dual-licensed crates use MIT where offered. The installed notices also
# retain upstream alternative licenses and notices for build-time components.
License:        MIT AND ISC AND Unicode-3.0 AND Unicode-DFS-2016
Source0:        %{name}-%{version}.tar
ExclusiveArch:  x86_64
BuildRequires:  bash, binutils, coreutils, diffutils, python3, tar
BuildRequires:  /usr/bin/checkmodule, /usr/bin/semodule_package
Requires:       systemd, policycoreutils, selinux-policy-targeted
Requires(pre):  shadow-utils, glibc-common
Requires(post): policycoreutils, libselinux-utils, selinux-policy-targeted, systemd
Requires(preun): systemd, policycoreutils, libselinux-utils
Requires(postun): policycoreutils, libselinux-utils, systemd

%description
ISG provides a local NVML control service, a command-line client, and a private
standalone virtual GPU. It includes scan control, telemetry recording and an
optional, unprivileged read-only provider. The service authenticates local
control requests and its managed providers using kernel Unix peer credentials.

%package gui
Summary:        Graphical GPU telemetry and controls for ISG
# Apache-2.0 also covers the color conversion crates that offer BSD-3-Clause.
# Hack, Noto Emoji and Ubuntu Light carry their own embedded font licenses.
# The KDE blur protocol specification is installed as source alongside its license.
License:        MIT AND Apache-2.0 AND ISC AND Unicode-3.0 AND Unicode-DFS-2016 AND OFL-1.1 AND Ubuntu-font-1.0 AND Bitstream-Vera AND LGPL-2.1-or-later
Requires:       %{name}%{?_isa} = %{version}-%{release}
Requires:       hicolor-icon-theme
# winit, glutin and their input backends open these by SONAME at runtime.
Requires:       libEGL.so.1()(64bit), libGL.so.1()(64bit)
Requires:       libwayland-client.so.0()(64bit), libwayland-egl.so.1()(64bit)
Requires:       libX11.so.6()(64bit), libX11-xcb.so.1()(64bit), libxcb.so.1()(64bit)
Requires:       libXcursor.so.1()(64bit), libXi.so.6()(64bit)
Requires:       libxkbcommon.so.0()(64bit), libxkbcommon-x11.so.0()(64bit)

%description gui
Follow GPU sensors, edit frequency and fan curves, and try device profiles
from a normal X11 or Wayland session. The desktop talks to the ISG service
over its local socket. The service authorizes each control request.

%prep
%setup -q
bash scripts/check-elf.sh bin

%build
sh selinux/build.sh compiled

%install
install -Dpm0755 bin/isgd %{buildroot}%{_sbindir}/isgd
install -Dpm0755 bin/isgctl %{buildroot}%{_bindir}/isgctl
# Give the provider entrypoint a distinct inode for its confined SELinux label.
install -Dpm0755 bin/isgctl %{buildroot}%{_libexecdir}/isg/plugins/isgctl
install -Dpm0755 bin/isg-sim %{buildroot}%{_bindir}/isg-sim
install -Dpm0755 bin/isg-gui %{buildroot}%{_bindir}/isg-gui
install -Dpm0644 desktop/%{desktopid}.desktop %{buildroot}%{_datadir}/applications/%{desktopid}.desktop
install -Dpm0644 desktop/%{desktopid}.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{desktopid}.svg
install -Dpm0644 desktop/%{componentid}.metainfo.xml %{buildroot}%{_datadir}/metainfo/%{componentid}.metainfo.xml
install -Dpm0644 systemd/isgd.service %{buildroot}%{unitdir}/isgd.service
install -Dpm0644 systemd/isg-sim.service %{buildroot}%{unitdir}/isg-sim.service
install -Dpm0644 udev/70-isg.rules %{buildroot}%{udevrules}/70-isg.rules
install -Dpm0644 compiled/isg.pp %{buildroot}%{policydir}/packages/isg.pp
install -Dpm0644 compiled/isg_v02_nss.pp %{buildroot}%{policydir}/packages/isg_v02_nss.pp
install -Dpm0755 compiled/v02-nss.sh %{buildroot}%{_datadir}/isg/v02-nss.sh
install -Dpm0644 selinux/isg.if %{buildroot}%{policydir}/devel/include/contrib/isg.if
install -Dpm0644 systemd/sim.conf %{buildroot}%{_datadir}/isg/sim.conf
install -Dpm0644 systemd/sim.conf %{buildroot}%{_docdir}/isg/sim.conf
install -Dpm0644 LICENSE %{buildroot}%{_licensedir}/isg/LICENSE
install -Dpm0644 licenses/CORE-NOTICES.txt %{buildroot}%{_licensedir}/isg/CORE-NOTICES.txt
install -Dpm0644 licenses/RUST-LIBRARY-NOTICES.txt %{buildroot}%{_licensedir}/isg/RUST-LIBRARY-NOTICES.txt
install -Dpm0644 LICENSE %{buildroot}%{_licensedir}/isg-gui/LICENSE
install -Dpm0644 licenses/GUI-NOTICES.txt %{buildroot}%{_licensedir}/isg-gui/GUI-NOTICES.txt
install -Dpm0644 licenses/wayland-blur.xml %{buildroot}%{_licensedir}/isg-gui/wayland-blur.xml
find %{buildroot} -depth -exec touch -h -d "@${SOURCE_DATE_EPOCH:-1796601600}" {} +

%check
cmp bin/isgd %{buildroot}%{_sbindir}/isgd
cmp bin/isgctl %{buildroot}%{_bindir}/isgctl
cmp bin/isgctl %{buildroot}%{_libexecdir}/isg/plugins/isgctl
cmp bin/isg-sim %{buildroot}%{_bindir}/isg-sim
cmp bin/isg-gui %{buildroot}%{_bindir}/isg-gui
python3 -B desktop/check.py --installed-root %{buildroot}

%pre
getent group isg-admin >/dev/null || /usr/sbin/groupadd --system isg-admin

%post
set -e
install -d -m 0700 -o root -g root /var/lib/isg /var/lib/isg-sim
# In an image build the on-disk store is just as important as on a live host.
/usr/sbin/semodule -n -s targeted -X 200 -i %{policydir}/packages/isg.pp
if /usr/sbin/selinuxenabled; then
    /usr/sbin/load_policy
    for path in %{_sbindir}/isgd %{_bindir}/isg-sim %{unitdir}/isgd.service /etc/isg /var/lib/isg /var/lib/isg-sim /run/isg /run/isg-sim \
            %{_libexecdir}/isg/plugins /etc/systemd/system/isg-plugin-*.service /etc/systemd/system/isg-plugin-*.service.d \
            %{unitdir}/isg-plugin-*.service %{unitdir}/isg-plugin-*.service.d; do
        if [ -e "$path" ]; then /usr/sbin/restorecon -R "$path"; fi
    done
fi
if [ -d /run/systemd/system ]; then systemctl daemon-reload; fi
if [ -S /run/udev/control ]; then udevadm control --reload-rules; fi

%preun
set -e
if [ "$1" -eq 0 ]; then
    if [ -d /run/systemd/system ]; then systemctl stop isgd.service isg-sim.service; fi
    systemctl --root=/ --no-reload disable isgd.service isg-sim.service
    # The HID label is assigned by an opt-in udev rule. Restore the distro's
    # pathname context on enrolled nodes while the type is still installed.
    if /usr/sbin/selinuxenabled; then
        for node in /dev/hidraw[0-9]*; do
            [ -c "$node" ] || continue
            node_context=$(stat -c '%%C' -- "$node" 2>/dev/null) || continue
            case "$node_context" in
                *:isg_plugin_hid_device_t:*) /usr/sbin/restorecon -F "$node" || [ ! -e "$node" ] ;;
            esac
        done
    fi
fi

%postun
set -e
if [ "$1" -eq 0 ]; then
    /usr/sbin/semodule -n -s targeted -X 200 -r isg
    if /usr/sbin/selinuxenabled; then
        /usr/sbin/load_policy
        for path in /etc/isg /var/lib/isg /var/lib/isg-sim /run/isg /run/isg-sim \
                %{_libexecdir}/isg/plugins /etc/systemd/system/isg-plugin-*.service /etc/systemd/system/isg-plugin-*.service.d \
                %{unitdir}/isg-plugin-*.service %{unitdir}/isg-plugin-*.service.d; do
            if [ -e "$path" ]; then /usr/sbin/restorecon -R "$path"; fi
        done
    fi
elif /usr/sbin/selinuxenabled && [ -f %{unitdir}/isgd.service ]; then
    # The replacement RPM has loaded its own policy. On a downgrade the
    # restored vendor fragment must use that policy's distribution type.
    /usr/sbin/restorecon %{unitdir}/isgd.service
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    if [ "$1" -ge 1 ]; then systemctl try-restart isgd.service isg-sim.service; fi
fi
if [ -S /run/udev/control ]; then udevadm control --reload-rules; fi

%files
%attr(0755,root,root) %{_sbindir}/isgd
%attr(0755,root,root) %{_bindir}/isgctl
%dir %{_libexecdir}/isg
%dir %{_libexecdir}/isg/plugins
%attr(0755,root,root) %{_libexecdir}/isg/plugins/isgctl
%attr(0755,root,root) %{_bindir}/isg-sim
%{unitdir}/isgd.service
%{unitdir}/isg-sim.service
%{udevrules}/70-isg.rules
%dir %{policydir}/packages
%{policydir}/packages/isg.pp
%{policydir}/packages/isg_v02_nss.pp
%{_datadir}/isg/v02-nss.sh
%dir %{policydir}/devel
%dir %{policydir}/devel/include
%dir %{policydir}/devel/include/contrib
%{policydir}/devel/include/contrib/isg.if
%dir %{_datadir}/isg
%{_datadir}/isg/sim.conf
%doc %{_docdir}/isg
%license %{_licensedir}/isg

%files gui
%attr(0755,root,root) %{_bindir}/isg-gui
%{_datadir}/applications/%{desktopid}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{desktopid}.svg
%{_datadir}/metainfo/%{componentid}.metainfo.xml
%license %{_licensedir}/isg-gui
