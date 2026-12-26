%{!?isg_version:%global isg_version 0.5.0}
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

# Accept=yes can leave active per-connection services when the listener stops.
# Close admission first and wait for systemd to finish stopping every instance.
%define stop_compute() %{expand:
if [ -d /run/systemd/system ]; then
    instances='isg-compute@*.service'
    live_states=activating,active,reloading,deactivating
    for attempt in 1 2 3; do
        stopped=1
        systemctl stop isg-compute.socket || stopped=0
        systemctl stop "$instances" || stopped=0
        if [ "$stopped" -eq 1 ] && live=$(systemctl list-units --no-legend --no-pager --plain --state="$live_states" isg-compute.socket "$instances") && [ -z "$live" ]; then
            break
        fi
        if [ "$attempt" -eq 3 ]; then
            echo "isg: could not confirm shutdown of the private listener and workers" >&2
            exit 1
        fi
        sleep 1
    done
fi
if [ -d /run/isg-compute ] && [ ! -L /run/isg-compute ]; then
    rmdir --ignore-fail-on-non-empty -- /run/isg-compute
fi
}

# Restore only the private paths owned or created by this package. Socket
# activation may already have created the runtime directory and socket.
%define restore_compute_labels() %{expand:
for path in %{_libexecdir}/isg/isg-compute-worker %{unitdir}/isg-compute@.service %{unitdir}/isg-compute.socket /run/isg-compute /run/isg-compute/worker.sock; do
    if [ -e "$path" ] && [ ! -L "$path" ]; then /usr/sbin/restorecon "$path"; fi
done
}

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
Requires(pre):  shadow-utils, glibc-common, coreutils
Requires(post): policycoreutils, libselinux-utils, selinux-policy-targeted, systemd
Requires(preun): systemd, policycoreutils, libselinux-utils
Requires(postun): policycoreutils, libselinux-utils, systemd

%description
ISG provides a local GPU control service, a command-line client, and a private
simulator. It includes NVIDIA and AMD observations, scan control, telemetry
recording, an optional read-only provider, and a confined GPU compute worker.
The service authenticates local control requests and its managed providers
using kernel Unix peer credentials.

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
install -Dpm0755 bin/isg-compute-worker %{buildroot}%{_libexecdir}/isg/isg-compute-worker
install -Dpm0755 bin/isg-gui %{buildroot}%{_bindir}/isg-gui
install -Dpm0644 desktop/%{desktopid}.desktop %{buildroot}%{_datadir}/applications/%{desktopid}.desktop
install -Dpm0644 desktop/%{desktopid}.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/%{desktopid}.svg
install -Dpm0644 desktop/%{componentid}.metainfo.xml %{buildroot}%{_datadir}/metainfo/%{componentid}.metainfo.xml
install -Dpm0644 systemd/isgd.service %{buildroot}%{unitdir}/isgd.service
install -Dpm0644 systemd/isg-sim.service %{buildroot}%{unitdir}/isg-sim.service
install -Dpm0644 systemd/isg-compute.socket %{buildroot}%{unitdir}/isg-compute.socket
install -Dpm0644 systemd/isg-compute@.service %{buildroot}%{unitdir}/isg-compute@.service
install -Dpm0644 udev/70-isg.rules %{buildroot}%{udevrules}/70-isg.rules
install -Dpm0644 compiled/isg.pp %{buildroot}%{policydir}/packages/isg.pp
install -Dpm0644 compiled/isg_v02_nss.pp %{buildroot}%{policydir}/packages/isg_v02_nss.pp
install -Dpm0755 compiled/v02-nss.sh %{buildroot}%{_datadir}/isg/v02-nss.sh
install -Dpm0644 selinux/isg.if %{buildroot}%{policydir}/devel/include/contrib/isg.if
install -Dpm0644 systemd/sim.conf %{buildroot}%{_datadir}/isg/sim.conf
install -Dpm0644 systemd/compute-video-group.conf %{buildroot}%{_datadir}/isg/compute-video-group.conf
install -Dpm0644 systemd/sim.conf %{buildroot}%{_docdir}/isg/sim.conf
install -Dpm0644 examples/sim-v04.sh %{buildroot}%{_docdir}/isg/examples/sim-v04.sh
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
cmp bin/isg-compute-worker %{buildroot}%{_libexecdir}/isg/isg-compute-worker
cmp bin/isg-gui %{buildroot}%{_bindir}/isg-gui
for unit in isgd.service isg-sim.service isg-compute.socket isg-compute@.service; do
    cmp "systemd/$unit" "%{buildroot}%{unitdir}/$unit"
done
cmp systemd/compute-video-group.conf %{buildroot}%{_datadir}/isg/compute-video-group.conf
test ! -x %{buildroot}%{_datadir}/isg/compute-video-group.conf
cmp udev/70-isg.rules %{buildroot}%{udevrules}/70-isg.rules
cmp compiled/isg.pp %{buildroot}%{policydir}/packages/isg.pp
cmp examples/sim-v04.sh %{buildroot}%{_docdir}/isg/examples/sim-v04.sh
test ! -x %{buildroot}%{_docdir}/isg/examples/sim-v04.sh
python3 -B desktop/check.py --installed-root %{buildroot}
python3 -B scripts/check-systemd-units.py %{buildroot}%{unitdir} --video-dropin %{buildroot}%{_datadir}/isg/compute-video-group.conf
python3 -B scripts/check-udev-rules.py %{buildroot}%{udevrules}/70-isg.rules

%pre
set -eu
export LC_ALL=C
identity_error() {
    echo "isg: $*" >&2
    exit 1
}
group_gid() {
    entry=$(getent group "$1") || identity_error "missing group $1"
    local_entry=$(getent -s files group "$1") ||
        identity_error "group $1 must originate from local /etc/group"
    IFS=: read -r g_name g_pw gid g_rest <<EOF
$entry
EOF
    case "$gid" in ''|*[!0-9]*) identity_error "invalid GID for $1" ;; esac
    [ "$gid" -gt 0 ] || identity_error "$1 must have a nonzero GID"
    IFS=: read -r lg_name lg_pw local_gid lg_rest <<EOF
$local_entry
EOF
    [ "$gid" = "$local_gid" ] ||
        identity_error "group $1 must originate from local /etc/group"
    if [ "$1" = isg-compute ] && [ "$entry" != "$local_entry" ]; then
        identity_error "isg-compute group must be purely local"
    fi
    while IFS=: read -r f_name f_pw f_gid f_rest || [ -n "${f_name:-}" ]; do
        case "$f_gid" in ''|*[!0-9]*) continue ;; esac
        if [ "$f_gid" -eq "$gid" ] && [ "$f_name" != "$1" ]; then
            identity_error "group $1 shares a local GID"
        fi
    done < /etc/group
    by_gid=$(getent group "$gid") || identity_error "group $1 must have its own nonzero GID"
    IFS=: read -r rev_name rev_rest <<EOF
$by_gid
EOF
    [ "$rev_name" = "$1" ] || identity_error "group $1 must have its own nonzero GID"
    echo "$gid"
}
for group in isg-admin render isg-compute; do
    getent group "$group" >/dev/null || /usr/sbin/groupadd --system "$group"
done
admin_gid=$(group_gid isg-admin)
render_gid=$(group_gid render)
compute_gid=$(group_gid isg-compute)
if [ "$compute_gid" -eq "$admin_gid" ] || [ "$compute_gid" -eq "$render_gid" ] || [ "$admin_gid" -eq "$render_gid" ]; then
    identity_error "isg-compute, render and isg-admin must have distinct GIDs"
fi
if ! getent passwd isg-compute >/dev/null; then
    /usr/sbin/useradd --system --gid isg-compute --no-create-home --home-dir /nonexistent \
        --shell /sbin/nologin --no-log-init --comment 'ISG compute worker' isg-compute
fi
passwd_entry=$(getent passwd isg-compute) ||
    identity_error "isg-compute must own a local, non-root UID and its primary group"
local_passwd=$(getent -s files passwd isg-compute) ||
    identity_error "isg-compute must originate from local /etc/passwd"
[ "$passwd_entry" = "$local_passwd" ] ||
    identity_error "isg-compute must own a local, non-root UID and its primary group"
IFS=: read -r p_name p_pw p_uid p_gid p_gecos p_home p_shell <<EOF
$local_passwd
EOF
compute_uid=$(id -u isg-compute)
case "$compute_uid" in ''|*[!0-9]*) identity_error "invalid UID for isg-compute" ;; esac
if [ "$compute_uid" -le 0 ] || [ "$p_uid" != "$compute_uid" ] ||
    [ "$(id -g isg-compute)" -ne "$compute_gid" ] || [ "$p_gid" != "$compute_gid" ]; then
    identity_error "isg-compute must own a local, non-root UID and its primary group"
fi
while IFS=: read -r f_name f_pw f_uid f_rest || [ -n "${f_name:-}" ]; do
    case "$f_uid" in ''|*[!0-9]*) continue ;; esac
    if [ "$f_uid" -eq "$compute_uid" ] && [ "$f_name" != isg-compute ]; then
        identity_error "isg-compute shares a local UID"
    fi
done < /etc/passwd
by_uid=$(getent passwd "$compute_uid") ||
    identity_error "the isg-compute UID belongs to another account"
IFS=: read -r rev_uid_name rev_uid_rest <<EOF
$by_uid
EOF
[ "$rev_uid_name" = isg-compute ] ||
    identity_error "the isg-compute UID belongs to another account"
case "$p_shell" in
    /sbin/nologin|/usr/sbin/nologin|/bin/false|/usr/bin/false) ;;
    *) identity_error "isg-compute must use a non-login shell" ;;
esac
[ "$p_pw" = x ] ||
    identity_error "isg-compute requires a locked password (shadowed /etc/passwd entry)"
shadow_entry=$(getent -s files shadow isg-compute) ||
    identity_error "isg-compute requires a locked password in local /etc/shadow"
IFS=: read -r s_name shadow_hash s_rest <<EOF
$shadow_entry
EOF
case "$shadow_hash" in
    '!'*|'*'*) ;;
    *) identity_error "isg-compute requires a locked password in local /etc/shadow" ;;
esac
if command -v passwd >/dev/null 2>&1; then
    pw_status=$(passwd -S isg-compute) ||
        identity_error "isg-compute requires a locked password"
    read -r pw_user pw_state pw_rest <<EOF
$pw_status
EOF
    case "${pw_user:-}:${pw_state:-}" in
        isg-compute:LK|isg-compute:L) ;;
        *) identity_error "isg-compute requires a locked password" ;;
    esac
fi
# The unit itself grants render access. Never silently strip administrator-
# configured groups or let the worker inherit additional privileges.
memberships=$(id -G isg-compute)
for gid in $memberships; do
    if [ "$gid" -ne "$compute_gid" ] && [ "$gid" -ne "$render_gid" ]; then
        identity_error "isg-compute belongs to an unexpected supplementary group (use an opt-in systemd drop-in instead of adding isg-compute to /etc/group)"
    fi
done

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
    %{restore_compute_labels}
fi
if [ -d /run/systemd/system ]; then systemctl daemon-reload; fi
if [ -S /run/udev/control ]; then udevadm control --reload-rules; fi

%triggerprein -- isg < 0.4.0
set -e
# The older incoming core loads its policy in post, before our preun runs.
# Its installation must see the dedicated listener and workers already stopped.
if [ -f %{unitdir}/isg-compute.socket ]; then
    %{stop_compute}
fi

%preun
set -e
if [ "$1" -eq 0 ]; then
    if [ -d /run/systemd/system ]; then systemctl stop isgd.service isg-sim.service; fi
    %{stop_compute}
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
        %{restore_compute_labels}
    fi
elif /usr/sbin/selinuxenabled; then
    # The replacement RPM has loaded its own policy. On a downgrade the
    # restored vendor fragment must use that policy's distribution type.
    if [ -f %{unitdir}/isgd.service ]; then /usr/sbin/restorecon %{unitdir}/isgd.service; fi
    %{restore_compute_labels}
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    if [ "$1" -ge 1 ]; then systemctl try-restart isgd.service isg-sim.service; fi
fi
if [ -S /run/udev/control ]; then udevadm control --reload-rules; fi

%files
%defattr(-,root,root,-)
%attr(0755,root,root) %{_sbindir}/isgd
%attr(0755,root,root) %{_bindir}/isgctl
%dir %{_libexecdir}/isg
%dir %{_libexecdir}/isg/plugins
%attr(0755,root,root) %{_libexecdir}/isg/plugins/isgctl
%attr(0755,root,root) %{_bindir}/isg-sim
%attr(0755,root,root) %{_libexecdir}/isg/isg-compute-worker
%{unitdir}/isgd.service
%{unitdir}/isg-sim.service
%attr(0644,root,root) %{unitdir}/isg-compute.socket
%attr(0644,root,root) %{unitdir}/isg-compute@.service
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
%attr(0644,root,root) %{_datadir}/isg/compute-video-group.conf
%doc %{_docdir}/isg
%license %{_licensedir}/isg

%files gui
%defattr(-,root,root,-)
%attr(0755,root,root) %{_bindir}/isg-gui
%{_datadir}/applications/%{desktopid}.desktop
%{_datadir}/icons/hicolor/scalable/apps/%{desktopid}.svg
%{_datadir}/metainfo/%{componentid}.metainfo.xml
%license %{_licensedir}/isg-gui
