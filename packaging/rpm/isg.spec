%{!?isg_version:%global isg_version 0.1.0}
%global debug_package %{nil}
%global _build_id_links none
# Shipped EL8 binaries have already passed the common ABI and checksum checks.
%global __brp_strip %{nil}
%global __brp_strip_comment_note %{nil}
%global use_source_date_epoch_as_buildtime 1
%global clamp_mtime_to_source_date_epoch 1
%global unitdir %{_prefix}/lib/systemd/system
%global udevrules %{_prefix}/lib/udev/rules.d
%global policydir %{_datadir}/selinux

Name:           isg
Version:        %{isg_version}
Release:        1%{?dist}
Summary:        Headless GPU control and telemetry
License:        MIT
Source0:        %{name}-%{version}.tar
ExclusiveArch:  x86_64
BuildRequires:  bash, binutils, coreutils, diffutils, python3, tar
BuildRequires:  /usr/bin/checkmodule, /usr/bin/semodule_package
Requires:       systemd, policycoreutils, selinux-policy-targeted
Requires(pre):  shadow-utils, glibc-common
Requires(post): policycoreutils, libselinux-utils, selinux-policy-targeted, systemd
Requires(preun): systemd
Requires(postun): policycoreutils, libselinux-utils, systemd

%description
ISG provides a local NVML control service, a command-line client, and a private
standalone virtual GPU. The service authenticates control requests using the
kernel's Unix peer credentials. The optional simulator keeps its own state.

%prep
%setup -q
bash scripts/check-elf.sh bin

%build
sh selinux/build.sh compiled

%install
install -Dpm0755 bin/isgd %{buildroot}%{_sbindir}/isgd
install -Dpm0755 bin/isgctl %{buildroot}%{_bindir}/isgctl
install -Dpm0755 bin/isg-sim %{buildroot}%{_bindir}/isg-sim
install -Dpm0644 systemd/isgd.service %{buildroot}%{unitdir}/isgd.service
install -Dpm0644 systemd/isg-sim.service %{buildroot}%{unitdir}/isg-sim.service
install -Dpm0644 udev/70-isg.rules %{buildroot}%{udevrules}/70-isg.rules
install -Dpm0644 compiled/isg.pp %{buildroot}%{policydir}/packages/isg.pp
install -Dpm0644 selinux/isg.if %{buildroot}%{policydir}/devel/include/contrib/isg.if
install -Dpm0644 systemd/sim.conf %{buildroot}%{_datadir}/isg/sim.conf
install -Dpm0644 systemd/sim.conf %{buildroot}%{_docdir}/isg/sim.conf
install -Dpm0644 LICENSE %{buildroot}%{_licensedir}/isg/LICENSE
find %{buildroot} -depth -exec touch -h -d "@${SOURCE_DATE_EPOCH:-1796601600}" {} +

%check
cmp bin/isgd %{buildroot}%{_sbindir}/isgd
cmp bin/isgctl %{buildroot}%{_bindir}/isgctl
cmp bin/isg-sim %{buildroot}%{_bindir}/isg-sim

%pre
getent group isg-admin >/dev/null || /usr/sbin/groupadd --system isg-admin

%post
set -e
install -d -m 0700 -o root -g root /var/lib/isg /var/lib/isg-sim
# In an image build the on-disk store is just as important as on a live host.
/usr/sbin/semodule -n -s targeted -X 200 -i %{policydir}/packages/isg.pp
if /usr/sbin/selinuxenabled; then
    /usr/sbin/load_policy
    for path in %{_sbindir}/isgd %{_bindir}/isg-sim /etc/isg /var/lib/isg /var/lib/isg-sim /run/isg /run/isg-sim \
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
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload
    if [ "$1" -ge 1 ]; then systemctl try-restart isgd.service isg-sim.service; fi
fi
if [ -S /run/udev/control ]; then udevadm control --reload-rules; fi

%files
%attr(0755,root,root) %{_sbindir}/isgd
%attr(0755,root,root) %{_bindir}/isgctl
%attr(0755,root,root) %{_bindir}/isg-sim
%{unitdir}/isgd.service
%{unitdir}/isg-sim.service
%{udevrules}/70-isg.rules
%dir %{policydir}/packages
%{policydir}/packages/isg.pp
%dir %{policydir}/devel
%dir %{policydir}/devel/include
%dir %{policydir}/devel/include/contrib
%{policydir}/devel/include/contrib/isg.if
%dir %{_datadir}/isg
%{_datadir}/isg/sim.conf
%doc %{_docdir}/isg
%license %{_licensedir}/isg
