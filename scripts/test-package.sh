#!/usr/bin/env bash
# Installs and removes ISG on a fresh, disposable test system.
set -euo pipefail
export LC_ALL=C DEBIAN_FRONTEND=noninteractive

fail() { echo "Package test: $*" >&2; exit 1; }
if [[ $# -lt 4 ]]; then
    echo "Usage: sudo bash scripts/test-package.sh deb|rpm RELEASE_DIRECTORY CORE GUI [--upgrade-from OLD_CORE [--upgrade-from-gui OLD_GUI]] [--systemd|--enforcing]" >&2
    exit 2
fi
[[ $EUID = 0 ]] || fail "package installation and removal require root"
kind=$1
bindir=$(realpath -- "$2")
core=$(realpath -- "$3")
gui=$(realpath -- "$4")
shift 4
mode=
previous=
previous_gui=
candidate_version=
baseline_version=
baseline_compute_uid=
baseline_compute_gid=
while [[ $# -gt 0 ]]; do
    case "$1" in
        --upgrade-from)
            [[ $# -ge 2 && -z $previous ]] || fail "expected one previous core package"
            previous=$(realpath -- "$2")
            shift 2 ;;
        --upgrade-from-gui)
            [[ $# -ge 2 && -z $previous_gui ]] || fail "expected one previous desktop package"
            previous_gui=$(realpath -- "$2")
            shift 2 ;;
        --systemd|--enforcing)
            [[ -z $mode ]] || fail "select one systemd mode"
            mode=$1
            shift ;;
        *) fail "unknown option $1" ;;
    esac
done
[[ -z $previous_gui || -n $previous ]] || fail "the previous desktop package requires the matching previous core"
scope_test_bin=
if [[ -n ${ISG_INSTALLED_SCOPE_TEST_BIN:-} ]]; then
    scope_test_bin=$(realpath -- "$ISG_INSTALLED_SCOPE_TEST_BIN")
    [[ -f $scope_test_bin && -x $scope_test_bin ]] ||
        fail "ISG_INSTALLED_SCOPE_TEST_BIN must be an executable file: $ISG_INSTALLED_SCOPE_TEST_BIN"
fi
apt_options=()
dnf_options=()
offline=${ISG_PACKAGE_OFFLINE:-0}
case "$offline" in
    0) ;;
    1) apt_options+=(--no-download); dnf_options+=("--disablerepo=*") ;;
    *) fail "ISG_PACKAGE_OFFLINE must be 0 or 1" ;;
esac
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
cd -- "$root"
. /etc/os-release
printf 'Package test on %s, %s, kernel %s, %s\n' "$PRETTY_NAME" "$(uname -m)" "$(uname -r)" "$(getconf GNU_LIBC_VERSION)"
bash scripts/check-elf.sh "$bindir"
python3 -B scripts/check-package-split.py "$kind" "$core" "$gui"
provider_helper=/usr/libexec/isg/plugins/isgctl
worker=/usr/libexec/isg/isg-compute-worker
compute_socket=/run/isg-compute/worker.sock
for file in /usr/sbin/isgd /usr/bin/isg-sim /usr/bin/isgctl /usr/bin/isg-gui "$provider_helper" "$worker" "$compute_socket"; do
    [[ ! -e $file && ! -L $file ]] || fail "use a fresh test system, $file exists"
done
for dir in /var/lib/isg /var/lib/isg-sim; do
    if [[ -e $dir && -n $(find "$dir" -mindepth 1 -maxdepth 1 -print -quit) ]]; then
        fail "disposable host required: $dir already contains data"
    fi
done
ubi_gap=${ISG_UBI_MISSING_XKB_X11:-0}
case "$ubi_gap" in
    0) ;;
    1) [[ $ID = rhel && $kind = rpm && $offline = 1 && -z $mode && -f /etc/yum.repos.d/ubi.repo ]] || fail "public UBI gap is inapplicable"
       if rpm -q --whatprovides 'libxkbcommon-x11.so.0()(64bit)' >/dev/null; then fail "XKB X11 is already available"; fi ;;
    *) fail "invalid UBI dependency result" ;;
esac
if [[ -n $mode ]]; then
    [[ $(cat /proc/1/comm) = systemd ]] || fail "systemd must be PID 1"
    for prefix in /etc/systemd/system /run/systemd/system; do
        for name in isgd.service isg-sim.service isg-compute.socket isg-compute@.service; do
            [[ ! -e $prefix/$name && ! -e $prefix/$name.d ]] || fail "pre-existing service override for $name"
        done
    done
fi
audit_dbus=
audit_ok=1
if [[ $mode = --enforcing ]]; then
    [[ $kind = rpm && $(getenforce) = Enforcing ]] || fail "requires an enforcing SELinux RPM host"
    systemctl is-active --quiet auditd.service || fail "Enforcing lifecycle test requires active auditd"
    audit_status=$(auditctl -s)
    grep -Eq '^enabled[[:space:]]+[12]$' <<< "$audit_status" || fail "kernel auditing is off"
    lost_before=$(awk '$1 == "lost" {print $2}' <<< "$audit_status")
    [[ $lost_before = 0 ]] || fail "kernel audit loss counter must be zero before the package lifecycle"
    read -r audit_date audit_time < <(date '+%x %T')
    audit_tag="isg-package-$$-$(date +%s%N)"
    audit_dir=$(mktemp -d -- "${ISG_PACKAGE_AUDIT_DIR:-${TMPDIR:-/var/tmp}}/isg-package-audit.XXXXXXXX")
    printf 'Raw package audit evidence: %s\n' "$audit_dir"
    if [[ $ID = rocky && ${VERSION_ID%%.*} = 8 ]]; then
        audit_dbus="$audit_dir/rocky8-dbus-identity.json"
        python3 -B scripts/test-package-audit.py --snapshot-rocky8-dbus > "$audit_dbus"
        cat -- "$audit_dbus"
    fi
    auditctl -m "$audit_tag-begin"
fi

# Units with PrivateTmp must be able to execute the installed binaries.
work=$(mktemp -d /run/isg-package-test.XXXXXXXX)
chmod 0755 "$work"
marker=
dropin=
control_state=
sim_state=
config_state=
created_config_dir=0
compat_active=0
created_users=()
created_mailboxes=()
remove_test_dropin() {
    rm -f -- "$dropin"
    rmdir -- "${dropin%/*}"
    dropin=
    systemctl daemon-reload
}
clear_dropin() {
    if [[ -n $dropin ]]; then
        local service active=()
        for service in isgd.service isg-sim.service; do
            if systemctl is-active --quiet "$service"; then active+=("$service"); fi
        done
        if (( ${#active[@]} )); then systemctl stop "${active[@]}"; fi
        remove_test_dropin
    fi
}
cleanup() {
    local account file
    clear_dropin
    if [[ $compat_active = 1 ]]; then sh "$work/v02-nss.sh" remove; fi
    if [[ -n $marker ]]; then rm -f -- "$marker"; fi
    if [[ -n $control_state ]]; then rm -rf -- "$control_state"; fi
    if [[ -n $sim_state ]]; then rm -rf -- "$sim_state"; fi
    if [[ -n $config_state ]]; then rm -rf -- "$config_state"; fi
    if [[ $created_config_dir = 1 ]]; then rmdir -- /etc/isg; fi
    for file in "${created_mailboxes[@]}"; do
        if [[ -f $file && ! -L $file && ! -s $file && $(stat -c %U "$file") == "${file##*/}" ]]; then
            rm -f -- "$file"
        fi
    done
    for account in "${created_users[@]}"; do userdel "$account"; done
    rm -rf -- "$work"
}
trap cleanup EXIT
policy_installed() {
    awk '$1 == 200 && $2 == "isg" { found = 1 } END { exit !found }' <<< "$1"
}
check_compat_absent() {
    local list
    list=$(semodule -s targeted -lfull)
    if awk '$2 == "isg_v02_nss" {found=1} END {exit !found}' <<< "$list"; then fail "legacy NSS module still registered"; fi
    [[ ! -e /var/lib/isg-v02-nss && ! -L /var/lib/isg-v02-nss ]] || fail "legacy module ownership receipt still present"
}
install_compat() {
    sh "$work/v02-nss.sh" install "$work/isg_v02_nss.pp"
    compat_active=1
}
remove_compat() {
    sh "$work/v02-nss.sh" remove
    compat_active=0
    check_compat_absent
}
policy_transaction() {
    local name=$1 pre post
    shift
    if [[ -z $audit_dbus ]]; then "$@"; return; fi
    pre=$(python3 -B scripts/test-package-audit.py --policy-observation)
    auditctl -m "$audit_tag-tx-$name-begin-$pre"
    "$@"
    post=$(python3 -B scripts/test-package-audit.py --policy-observation)
    auditctl -m "$audit_tag-tx-$name-commit-$post"
}
capture_audit() {
    local end_marker=$1 output=$2 rc
    for _ in {1..50}; do
        rc=0
        ausearch --input-logs --raw --start "$audit_date" "$audit_time" > "$output" || rc=$?
        [[ $rc = 0 || $rc = 1 ]] || fail "could not read native audit records"
        if grep -Fq -- "$end_marker " "$output"; then return; fi
        sleep 0.2
    done
    fail "missing kernel audit marker $end_marker"
}
wait_for_dbus_policyload() {
    local seq=$1 rc
    for _ in {1..30}; do
        rc=0
        ausearch --input-logs --raw --start "$audit_date" "$audit_time" -m USER_AVC > "$work/dbus-delivery" || rc=$?
        [[ $rc = 0 || $rc = 1 ]] || { echo 'Cannot read the D-Bus policy notification queue' >&2; return 1; }
        if grep -Fq "avc:  received policyload notice (seqno=$seq) " "$work/dbus-delivery"; then return; fi
        sleep 1
    done
    echo "Did not observe the system bus consume the final kernel policy sequence $seq" >&2
    return 1
}
install_pkg() {
    if [[ $kind = deb ]]; then
        if [[ $offline = 1 ]]; then
            dpkg -i "$@"
            apt-get check
        else
            apt-get -y install "$@"
        fi
    else
        dnf -y "${dnf_options[@]}" --setopt=tsflags= install "$@"
    fi
}
downgrade_pkg() {
    if [[ $kind = deb && $offline = 0 ]]; then
        apt-get -y --allow-downgrades install "$@"
    elif [[ $kind = deb ]]; then
        install_pkg "$@"
    else
        dnf -y "${dnf_options[@]}" --setopt=tsflags= downgrade "$@"
    fi
}
remove_pkg() {
    if [[ $kind = deb ]]; then apt-get -y "${apt_options[@]}" purge "$1"
    else dnf -y "${dnf_options[@]}" --setopt=clean_requirements_on_remove=False remove "$1"; fi
}
installed_paths() {
    if [[ $kind = deb ]]; then dpkg-query -L "$1"; else rpm -ql "$1"; fi
}
verify_installed() {
    local name=$1 file=$2
    if [[ $kind = deb ]]; then
        [[ $(dpkg-query -W -f='${Status} ${Version}' "$name") = "install ok installed $(dpkg-deb -f "$file" Version)" ]]
    else
        [[ $(rpm -q --qf '%{VERSION}-%{RELEASE}' "$name") = "$(rpm -qp --qf '%{VERSION}-%{RELEASE}' "$file")" ]]
        rpm -V "$name"
    fi
    if [[ $name = isg && $mode = --enforcing ]]; then
        local fragment=/usr/lib/systemd/system/isgd.service label
        matchpathcon -V "$fragment"
        label=$(stat -c '%C' -- "$fragment")
        if [[ $file = "$core" ]]; then
            [[ $label = *:isgd_unit_t:* ]] || fail "incorrect vendor unit context $label"
        elif [[ -z ${baseline_unit_label:-} ]]; then
            baseline_unit_label=$label
        elif [[ $label != "$baseline_unit_label" ]]; then
            fail "downgrade did not restore the original vendor unit context $baseline_unit_label"
        fi
    fi
}
check_notices() {
    local name=$1 notices=$2 package=$3 dir license bytes file secondary archive
    if [[ $name == isg-gui ]]; then secondary=wayland-blur.xml; else secondary=RUST-LIBRARY-NOTICES.txt; fi
    if [[ $kind = rpm ]]; then
        dir="/usr/share/licenses/$name"
        cmp -- "$root/LICENSE" "$dir/LICENSE"
        license=$(rpm -q --qf '%{LICENSE}' "$name")
        [[ $license == *MIT* && $license == *ISC* && $license == *Unicode-3.0* && $license == *Unicode-DFS-2016* ]]
        if [[ $name == isg-gui ]]; then
            [[ $license == *Apache-2.0* && $license == *OFL-1.1* && $license == *Ubuntu-font-1.0* && $license == *Bitstream-Vera* && $license == *LGPL-2.1-or-later* ]]
        fi
        printf '%s RPM license: %s\n' "$name" "$license"
        for file in "$notices" "$secondary"; do cmp -- "$root/licenses/$file" "$dir/$file"; done
    else
        dir="/usr/share/doc/$name"
        [[ -f $dir/copyright && ! -L $dir/copyright ]]
        { cat "$root/LICENSE"; printf '\n'; cat "$root/licenses/$notices"; printf '\n'; cat "$root/licenses/RUST-LIBRARY-NOTICES.txt"; } > "$work/expected-copyright"
        bytes=$(wc -c < "$work/expected-copyright")
        tail -c "$bytes" "$dir/copyright" | cmp - "$work/expected-copyright"
        # Minimal images may exclude optional documentation during installation.
        archive="$work/doc-$name"
        mkdir -- "$archive"
        dpkg-deb --fsys-tarfile "$package" | tar -x -C "$archive" ".$dir/copyright" ".$dir/$notices" ".$dir/$secondary"
        cmp -- "$archive$dir/copyright" "$dir/copyright"
        for file in "$notices" "$secondary"; do
            cmp -- "$root/licenses/$file" "$archive$dir/$file"
            if [[ -e $dir/$file || -L $dir/$file ]]; then cmp -- "$root/licenses/$file" "$dir/$file"; fi
        done
    fi
}
verify_policy() {
    if [[ $kind = rpm ]]; then
        local policies
        policies=$(semodule -s targeted -lfull)
        policy_installed "$policies" || fail "targeted policy module missing"
    fi
}
profile_probe() {
    local run
    run=$(mktemp -d -- "$work/profile.XXXXXXXX")
    ISG_BINDIR="$work" python3 -B scripts/test-package-profile.py "$1" "$run" "$control_state" "$sim_state"
}
state_checksums() {
    find "$control_state" "$sim_state" "$config_state" -type f -print0 | sort -z | xargs -0 -r sha256sum
}
check_config_owner() {
    [[ $(stat -c '%a %U %G' "$config_state/provider.json") = '640 root isg-admin' ]]
    [[ $(getent group isg-admin | cut -d: -f3) = "$admin_gid" ]]
}
start_installed_sim() {
    local sim_template=/usr/share/isg/sim.conf
    [[ -z $dropin ]]
    mkdir -- /run/systemd/system/isgd.service.d
    dropin=/run/systemd/system/isgd.service.d/90-package-test.conf
    install -m0644 -- "$sim_template" "$dropin"
    systemctl daemon-reload
    systemctl start isgd.service
}
installed_main_pid() {
    local service=$1 binary=$2 pid
    systemctl is-active --quiet "$service" || fail "$service is not active"
    pid=$(systemctl show -p MainPID --value "$service")
    [[ $pid =~ ^[1-9][0-9]*$ ]] || fail "$service returned invalid MainPID '$pid'"
    if [[ ! $binary -ef /proc/$pid/exe ]]; then
        {   systemctl show -p ActiveState -p SubState -p MainPID -p ExecMainPID "$service"
            readlink -v -- "/proc/$pid/exe"
            stat -Lc '%n device:inode=%d:%i' -- "$binary" "/proc/$pid/exe"
        } >&2 || :
        fail "$service PID $pid does not match its installed ELF $binary"
    fi
    printf '%s\n' "$pid"
}
verify_active_sim() {
    local ready=0
    # Type=simple declares the controller started before systemd executes its ELF.
    # Wait for the installed controller to answer before inspecting the running image.
    for _ in {1..150}; do
        if [[ -S /run/isg/isgd.sock ]] && isgctl --socket /run/isg/isgd.sock --json whoami > "$work/live-identity.json" 2>/dev/null; then
            python3 -B -c 'import json,sys; assert json.load(sys.stdin)["sim_mode"] is True' < "$work/live-identity.json"
            ready=1
            break
        fi
        sleep 0.1
    done
    if [[ $ready = 0 ]]; then
        journalctl -b --no-pager -n 20 -u isgd.service -u isg-sim.service >&2 || :
        fail "installed simulator-mode service did not answer whoami"
    fi
    installed_main_pid isgd.service /usr/sbin/isgd > /dev/null
    installed_main_pid isg-sim.service /usr/bin/isg-sim > /dev/null
}
ln -s /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$work/"
old_packages=()
new_packages=("$core")
if [[ $kind = deb ]]; then
    [[ $(dpkg-deb -f "$core" Package) = isg ]] || fail "expected the candidate isg core DEB"
    candidate_version=$(dpkg-deb -f "$core" Version)
    candidate_version=${candidate_version%-*}
else
    [[ $(rpm -qp --qf '%{NAME}' "$core") = isg ]] || fail "expected the candidate isg core RPM"
    candidate_version=$(rpm -qp --qf '%{VERSION}' "$core")
fi
[[ -n $candidate_version ]] || fail "could not determine candidate package version"
if [[ -n $previous ]]; then
    if [[ $kind = deb ]]; then
        [[ $(dpkg-deb -f "$previous" Package) = isg ]] || fail "expected the previous isg core DEB"
        baseline_version=$(dpkg-deb -f "$previous" Version)
        baseline_version=${baseline_version%-*}
    else
        [[ $(rpm -qp --qf '%{NAME}' "$previous") = isg ]] || fail "expected the previous isg core RPM"
        baseline_version=$(rpm -qp --qf '%{VERSION}' "$previous")
    fi
    [[ $baseline_version = 0.4.0 || $baseline_version = 0.3.0 || $baseline_version = 0.2.0 ]] || fail "unsupported baseline $baseline_version"
    [[ $baseline_version != "$candidate_version" ]] || fail "baseline version $baseline_version matches candidate version $candidate_version"
    old_packages+=("$previous")
    if [[ -n $previous_gui ]]; then
        python3 -B scripts/check-package-split.py "$kind" "$previous" "$previous_gui"
        if [[ $ubi_gap = 0 ]]; then
            old_packages+=("$previous_gui")
            new_packages+=("$gui")
        else
            rpm2cpio "$previous_gui" | cpio -i --quiet --to-stdout ./usr/bin/isg-gui > "$work/old-gui"
            readelf --wide --file-header "$work/old-gui"
        fi
    fi
    if [[ $mode = --enforcing && $baseline_version = 0.2.0 ]]; then
        for entry in usr/share/isg/v02-nss.sh usr/share/selinux/packages/isg_v02_nss.pp; do
            rpm2cpio "$core" | cpio -i --quiet --to-stdout "./$entry" > "$work/${entry##*/}"
            [[ -s $work/${entry##*/} ]] || fail "missing compatibility payload $entry"
        done
        policy_transaction compat-before-baseline install_compat
    fi
    policy_transaction baseline-install install_pkg "${old_packages[@]}"
    verify_installed isg "$previous"
    if [[ $baseline_version = 0.3.0 || $baseline_version = 0.4.0 ]]; then
        sha256sum -- "$provider_helper" > "$work/previous-provider.sha256"
    fi
    if [[ $baseline_version = 0.4.0 ]]; then
        sha256sum -- "$worker" > "$work/previous-worker.sha256"
        baseline_compute_uid=$(id -u isg-compute)
        baseline_compute_gid=$(getent group isg-compute | cut -d: -f3)
        [[ $baseline_compute_uid -gt 0 && $baseline_compute_gid -gt 0 && $(id -g isg-compute) = "$baseline_compute_gid" ]] ||
            fail "invalid baseline compute service identity"
    fi
    if [[ ${#old_packages[@]} = 2 ]]; then verify_installed isg-gui "$previous_gui"; fi
    if [[ ! -d /etc/isg ]]; then mkdir -m0755 -- /etc/isg; created_config_dir=1; fi
    config_state=$(mktemp -d /etc/isg/upgrade.XXXXXXXX)
    printf '%s\n' '{"version":1,"enabled":false}' > "$config_state/provider.json"
    chown root:isg-admin "$config_state/provider.json"
    chmod 0640 "$config_state/provider.json"
    admin_gid=$(getent group isg-admin | cut -d: -f3)
    control_state=$(mktemp -d /var/lib/isg/upgrade.XXXXXXXX)
    sim_state=$(mktemp -d /var/lib/isg-sim/upgrade.XXXXXXXX)
    profile_probe seed
    state_checksums > "$work/previous.sha256"
    if [[ -n $mode ]]; then
        if systemctl is-active --quiet isgd.service || systemctl is-active --quiet isg-sim.service ||
                { [[ $baseline_version = 0.4.0 ]] && systemctl is-active --quiet isg-compute.socket; }; then
            fail "baseline package enabled a service at first installation"
        fi
        start_installed_sim
        verify_active_sim
        cp -- "$dropin" "$work/previous-dropin"
    fi
fi
candidate_install=candidate-install
if [[ -n $previous ]]; then candidate_install=candidate-upgrade; fi
policy_transaction "$candidate_install" install_pkg "${new_packages[@]}"
verify_installed isg "$core"
if [[ $compat_active = 1 ]]; then
    cmp -- "$work/isg_v02_nss.pp" /usr/share/selinux/packages/isg_v02_nss.pp
    cmp -- "$work/v02-nss.sh" /usr/share/isg/v02-nss.sh
    policy_transaction compat-after-upgrade remove_compat
    systemctl restart isg-sim.service isgd.service
fi
if [[ $mode = --enforcing ]]; then check_compat_absent; fi
if [[ ${#new_packages[@]} = 2 ]]; then
    verify_installed isg-gui "$gui"
    cmp -- "$bindir/isg-gui" /usr/bin/isg-gui
    # Continue with the standalone headless installation, then exercise adding
    # the exact-version desktop again while the core daemon is running.
    remove_pkg isg-gui
    verify_installed isg "$core"
fi
check_notices isg CORE-NOTICES.txt "$core"
verify_policy
paths=$(installed_paths isg)
if [[ -n $previous ]]; then
    sha256sum --quiet --check "$work/previous.sha256"
    check_config_owner
    if [[ -n $mode ]]; then
        cmp -- "$work/previous-dropin" "$dropin"
        verify_active_sim
        if systemctl is-enabled --quiet isgd.service; then fail "upgrade enabled a previously disabled service"; fi
        clear_dropin
    fi
    profile_probe verify
    state_checksums > "$work/retained.sha256"
fi
getent group isg-admin >/dev/null
compute_uid=$(id -u isg-compute)
compute_gid=$(getent group isg-compute | cut -d: -f3)
[[ $compute_uid -gt 0 && $compute_gid -gt 0 && $(id -g isg-compute) = "$compute_gid" ]] || fail "invalid compute service identity"
if [[ -n $baseline_compute_uid ]]; then
    [[ $compute_uid = "$baseline_compute_uid" && $compute_gid = "$baseline_compute_gid" ]] ||
        fail "compute UID/GID changed across upgrade"
fi
getent group render >/dev/null
admin_gid=${admin_gid:-$(getent group isg-admin | cut -d: -f3)}
for dir in /var/lib/isg /var/lib/isg-sim; do
    [[ $(stat -c '%a %U %G' "$dir") = "700 root root" ]]
done
grep -Fxq -- "$provider_helper" <<< "$paths"
cmp -- "$bindir/isgctl" "$provider_helper"
[[ ! /usr/bin/isgctl -ef $provider_helper ]] || fail "ordinary CLI and confined provider must have distinct inodes"
[[ $(stat -c '%a %U %G' "$provider_helper") = '755 root root' ]]
mapfile -t owned_files < <(while IFS= read -r file; do
    if [[ -f $file || ( -L $file && ! -d $file ) ]]; then printf '%s\n' "$file"; fi
done <<< "$paths")
marker=$(mktemp /var/lib/isg/.package-test.XXXXXXXX)
printf '%s\n' "${marker##*/}" > "$marker"
sha256sum "$marker" > "$work/marker.sha256"
for name in isgd isgctl isg-sim isg-compute-worker; do
    file="/usr/bin/$name"
    if [[ $name = isgd ]]; then file=/usr/sbin/isgd; fi
    if [[ $name = isg-compute-worker ]]; then file=$worker; fi
    grep -Fxq -- "$file" <<< "$paths"
    cmp -- "$bindir/$name" "$file"
    env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list "$file"
done
[[ $(stat -c '%a %U %G' "$worker") = '755 root root' && ! -L $worker ]]
unit=$(awk '/^\/(usr\/)?lib\/systemd\/system\/isgd\.service$/' <<< "$paths")
rule=$(awk '/^\/(usr\/)?lib\/udev\/rules\.d\/70-isg\.rules$/' <<< "$paths")
sim_template=/usr/share/isg/sim.conf
sim_doc=/usr/share/doc/isg/sim.conf
video_template=/usr/share/isg/compute-video-group.conf
video_doc=/usr/share/doc/isg/compute-video-group.conf
grep -Fxq -- "$sim_template" <<< "$paths"
grep -Fxq -- "$video_template" <<< "$paths"
[[ -f $unit && -f ${unit%/*}/isg-sim.service && -f $rule && -f $sim_template ]]
[[ -f $video_template && ! -L $video_template && $(stat -c '%a %U %G' "$video_template") = '644 root root' ]]
for fragment in isgd.service isg-sim.service isg-compute.socket isg-compute@.service; do
    grep -Fxq -- "${unit%/*}/$fragment" <<< "$paths"
    cmp -- "packaging/systemd/$fragment" "${unit%/*}/$fragment"
done
cmp -- packaging/udev/70-isg.rules "$rule"
cmp -- packaging/systemd/sim.conf "$sim_template"
if [[ -e $sim_doc || -L $sim_doc ]]; then cmp -- "$sim_template" "$sim_doc"; fi
cmp -- packaging/systemd/compute-video-group.conf "$video_template"
if [[ -e $video_doc || -L $video_doc ]]; then cmp -- "$video_template" "$video_doc"; fi
python3 -B scripts/check-systemd-units.py "${unit%/*}" --video-dropin "$video_template"
desktop=/usr/share/applications/isg-gui.desktop
icon=/usr/share/icons/hicolor/scalable/apps/isg-gui.svg
metainfo=/usr/share/metainfo/io.github.skywalkeramd.isg.metainfo.xml
gui_files=(/usr/bin/isg-gui "$desktop" "$icon" "$metainfo")
for file in "${gui_files[@]}"; do
    if grep -Fxq "$file" <<< "$paths" || [[ -e $file || -L $file ]]; then fail "core installed GUI file $file"; fi
done
declare -A source_of=([/usr/bin/isg-gui]="$bindir/isg-gui" ["$desktop"]="packaging/desktop/${desktop##*/}"
    ["$icon"]="packaging/desktop/${icon##*/}" ["$metainfo"]="packaging/desktop/${metainfo##*/}")
check_roles() {
    local watcher=isg-qa-watch admin=isg-qa-admin account role mailbox
    for account in "$watcher" "$admin"; do
        if id "$account" >/dev/null 2>&1; then fail "test account $account already exists"; fi
        local groups=() missing_mailboxes=()
        for mailbox in /var/mail/"$account" /var/spool/mail/"$account"; do
            if [[ ! -e $mailbox && ! -L $mailbox ]]; then missing_mailboxes+=("$mailbox"); fi
        done
        if [[ $account = "$admin" ]]; then groups=(--groups isg-admin); role=administrator; else role=monitor; fi
        useradd --no-create-home --no-user-group --gid "$(id -g nobody)" "${groups[@]}" "$account"
        created_users+=("$account")
        for mailbox in "${missing_mailboxes[@]}"; do
            if [[ -f $mailbox && ! -L $mailbox && $(stat -c %U "$mailbox") == "$account" ]]; then
                created_mailboxes+=("$mailbox")
            fi
        done
        runuser -u "$account" -- /usr/bin/isgctl --json whoami | python3 -c '
import json, sys
reply = json.load(sys.stdin)
assert reply["effective_role"] == sys.argv[1] and reply["sim_mode"] is True, reply
assert reply["can_write"] is (sys.argv[1] == "administrator"), reply
print("Installed ordinary user:", reply)
' "$role"
    done
    if [[ $mode = --enforcing ]]; then
        bash packaging/selinux/check-client.sh "$watcher" "$admin"
    elif [[ -n ${ISG_PACKAGE_GUI_DISPLAY:-} ]]; then
        bash scripts/test-installed-gui.sh "$watcher" "$admin" "$ISG_PACKAGE_GUI_DISPLAY"
    fi
}
gui_roundtrip() {
    local file gui_paths before after
    if [[ $ubi_gap = 1 ]]; then
        # Verify the actual GUI files in the uninstalled RPM without bypassing DNF's resolver.
        for file in "${gui_files[@]}"; do
            rpm2cpio "$gui" | cpio -i --quiet --to-stdout ".$file" | cmp - "${source_of[$file]}"
        done
        echo "Verified desktop RPM payload; public UBI lacks its required libxkbcommon-x11.so.0 provider."
        return
    fi
    if [[ -n $mode ]]; then before=$(systemctl show -p MainPID --value isgd.service isg-sim.service); fi
    install_pkg "$gui"
    verify_installed isg-gui "$gui"
    check_notices isg-gui GUI-NOTICES.txt "$gui"
    gui_paths=$(installed_paths isg-gui)
    for file in "${gui_files[@]}"; do
        grep -Fxq "$file" <<< "$gui_paths"
        cmp -- "$file" "${source_of[$file]}"
    done
    for file in /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$provider_helper" "$worker" "$unit" "$rule" "$sim_template" \
            "$video_template" "${unit%/*}/isg-compute.socket" "${unit%/*}/isg-compute@.service"; do
        if grep -Fxq "$file" <<< "$gui_paths"; then fail "desktop package owns core file $file"; fi
    done
    [[ $(stat -c '%a %U %G' /usr/bin/isg-gui) = '755 root root' ]]
    env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list /usr/bin/isg-gui
    runuser -u nobody -- /usr/bin/isg-gui --help > "$work/gui-help"
    grep -Fq -- '--smoke-frames' "$work/gui-help"
    if [[ -n $mode ]]; then check_roles; fi
    remove_pkg isg-gui
    for file in "${gui_files[@]}"; do [[ ! -e $file && ! -L $file ]] || fail "$file survived desktop removal"; done
    verify_installed isg "$core"
    verify_policy
    if [[ -n $mode ]]; then
        after=$(systemctl show -p MainPID --value isgd.service isg-sim.service)
        [[ $before = "$after" ]] || fail "GUI installation/removal restarted a headless service"
        systemctl is-active --quiet isgd.service
        systemctl is-active --quiet isg-sim.service
        isgctl --json whoami | python3 -c 'import json,sys; assert json.load(sys.stdin)["sim_mode"] is True'
    fi
    echo "Verified same-version desktop add/remove and independently installed core."
}
ISG_BINDIR="$work" bash tests/run-e2e.sh
# Minimal images may exclude optional docs. Exercise the installed example
# when present, using the same source example on a nodocs installation.
demo=docs/examples/sim-v04.sh
installed_demo=/usr/share/doc/isg/examples/sim-v04.sh
if [[ -e $installed_demo || -L $installed_demo ]]; then
    [[ -f $installed_demo && ! -L $installed_demo && $(stat -c '%a %U %G' "$installed_demo") = '644 root root' ]]
    cmp -- "$demo" "$installed_demo"
    demo=$installed_demo
fi
env -u ISG_BINDIR TMPDIR="$work" bash "$demo"
if [[ -n $mode ]]; then
    if systemctl is-active --quiet isgd.service isg-sim.service isg-compute.socket; then
        fail "package started an ISG unit at install"
    fi
    if systemctl is-enabled --quiet isgd.service; then fail "package enabled the controller at install"; fi
    systemd-analyze verify "$unit" "${unit%/*}/isg-sim.service" "${unit%/*}/isg-compute.socket" "${unit%/*}/isg-compute@.service"
    start_installed_sim
    verify_active_sim
    python3 -B scripts/test-installed-compute.py
    if [[ -n $scope_test_bin ]]; then
        env LC_ALL=C TMPDIR="$work" "$scope_test_bin" \
            --ignored --exact stress_physical04::tests::packaged_scope_confirms_clean_exit_without_dispatching_gpu_work --nocapture
    fi
    if [[ $mode = --enforcing ]]; then python3 -B packaging/selinux/check-compute-policy.py; fi
    isgctl --json probe-caps > "$work/caps.json"
    isg-sim inspect --socket /run/isg-sim/device.sock > "$work/observed.json"
    python3 - "$work/caps.json" "$work/observed.json" <<'PY'
import json
import sys

def device_ids(path, only_online):
    with open(path) as stream:
        devices = json.load(stream)["devices"]
    return sorted((d["identity"]["bdf"], d["identity"]["uuid"]) for d in devices
                  if not only_online or d["online"])

reported = device_ids(sys.argv[1], False)
observed = device_ids(sys.argv[2], True)
if not observed or reported != observed:
    sys.exit("installed service device identities differ: {!r} != {!r}".format(reported, observed))
print("Installed service and simulator agree on {}".format(reported))
PY
    for entry in isgd.service:isgd_t isg-sim.service:isg_sim_t; do
        unit_name=${entry%:*}
        pid=$(systemctl show "$unit_name" --property MainPID --value)
        [[ $pid =~ ^[1-9][0-9]*$ ]] || fail "missing active PID for $unit_name"
        awk -v unit="$unit_name" -v pid="$pid" '
            $1 == "NoNewPrivs:" { nnp = $2 }
            $1 == "Seccomp:"    { seccomp = $2 }
            $1 == "CapBnd:"     { cap = $2 }
            END {
                printf "%s PID=%s NoNewPrivs=%s Seccomp=%s CapBnd=%s\n", unit, pid, nnp, seccomp, cap
                if (nnp != "1" || seccomp != "2" || cap !~ /^0+$/) exit 1
            }' "/proc/$pid/status" || fail "unexpected simulator sandbox for $unit_name"
        if [[ $mode = --enforcing ]]; then
            context=$(tr -d '\0' < "/proc/$pid/attr/current")
            [[ $context = *:"${entry#*:}":* ]] || fail "unexpected $unit_name SELinux context $context"
        fi
    done
    gui_roundtrip
    ISG_BINDIR="$work" bash tests/run-installed-unit-e2e.sh
    if [[ $mode = --enforcing ]]; then
        check_compat_absent
        intervals=(restart steady)
        last_edge=restart-end
        if [[ -n $audit_dbus ]]; then
            intervals=(managed restart steady held)
            last_edge=managed-end
            python3 -B scripts/test-package-audit.py --runtime-marker "$audit_tag" "$audit_dir" managed-begin
        fi
        python3 -B scripts/test-package-audit.py --start-runtime --candidate-version "$candidate_version" "$audit_tag" "$audit_dir" "$core" "$bindir"
        bash scripts/test-installed-provider.sh --steady-audit "$audit_tag" "$audit_dir" || audit_ok=0
        if [[ $audit_ok = 1 ]]; then
            verify_active_sim
            python3 -B scripts/test-installed-compute.py || audit_ok=0
            if [[ -n $scope_test_bin ]]; then
                env LC_ALL=C TMPDIR="$work" "$scope_test_bin" \
                    --ignored --exact stress_physical04::tests::packaged_scope_confirms_clean_exit_without_dispatching_gpu_work --nocapture || audit_ok=0
            fi
        fi
        python3 -B scripts/test-package-audit.py --end-runtime --candidate-version "$candidate_version" "$audit_tag" "$audit_dir" || audit_ok=0
        if [[ -n $audit_dbus ]]; then
            python3 -B scripts/test-package-audit.py --runtime-marker "$audit_tag" "$audit_dir" managed-end
        fi
        capture_audit "$audit_tag-$last_edge" "$audit_dir/runtime.audit"
        for interval in "${intervals[@]}"; do
            python3 -B scripts/test-package-audit.py --verify-runtime "$audit_tag" "$audit_dir" "$interval" \
                < "$audit_dir/runtime.audit" || audit_ok=0
        done
    else
        bash scripts/test-installed-provider.sh
    fi
    clear_dropin
    ISG_BINDIR="$work" bash tests/run-systemd-e2e.sh
else
    gui_roundtrip
fi
verify_removed() {
    local inventory file dir
    if [[ $kind = rpm ]]; then
        inventory=$(rpm -qa --qf '%{NAME}\n')
        grep -Fxq rpm <<< "$inventory" || fail "could not verify the RPM database inventory"
        policies=$(semodule -s targeted -lfull)
        if policy_installed "$policies"; then fail "policy module survived removal"; fi
    else
        # A config-files (rc) record is also a failed purge.
        inventory=$(dpkg-query -W -f='${Package}\n')
        grep -Fxq dpkg <<< "$inventory" || fail "could not verify the dpkg status database inventory"
    fi
    if grep -Ex 'isg|isg-gui' <<< "$inventory"; then fail "ISG package database record survived removal"; fi
    for file in "${owned_files[@]}" "${gui_files[@]}" "$provider_helper" "$unit" "${unit%/*}/isg-sim.service" "$video_template" "$video_doc"; do
        [[ ! -e $file && ! -L $file ]] || fail "$file survived removal"
    done
    sha256sum --quiet --check "$work/marker.sha256"
    [[ $(getent group isg-admin | cut -d: -f3) = "$admin_gid" ]]
    for dir in /var/lib/isg /var/lib/isg-sim; do [[ $(stat -c '%a %U %G' "$dir") = '700 root root' ]]; done
    if [[ -n $previous ]]; then sha256sum --quiet --check "$work/retained.sha256"; check_config_owner; fi
}
process_start() {
    local line
    local -a fields
    IFS= read -r line < "/proc/$1/stat" || return 1
    # Field 3 follows the final ')' of comm. Field 22 identifies this PID's birth.
    read -r -a fields <<< "${line##*) }"
    [[ ${fields[19]:-} =~ ^[0-9]+$ ]] || return 1
    printf '%s\n' "${fields[19]}"
}
check_compute_stopped() {
    local instances
    if systemctl is-active --quiet isg-compute.socket; then fail "private compute listener is still active"; fi
    instances=$(systemctl list-units --type=service --state=activating,active,reloading,deactivating \
        --no-legend --no-pager 'isg-compute@*.service')
    [[ -z $instances ]] || fail "worker instances survived the package transaction: $instances"
}
remove_running_core() {
    local service binary pid start current state rc file units
    local -A pids=() starts=()
    start_installed_sim
    verify_active_sim
    [[ -S /run/isg/isgd.sock && -S /run/isg-sim/device.sock && -S $compute_socket ]] || fail "missing live ISG socket"
    for service in isgd isg-sim; do
        binary=/usr/bin/$service
        if [[ $service = isgd ]]; then binary=/usr/sbin/isgd; fi
        pid=$(installed_main_pid "$service.service" "$binary")
        start=$(process_start "$pid")
        pids[$service]=$pid
        starts[$service]=$start
        printf 'Before removal: %s PID=%s start_ticks=%s executable=%s inode=%s\n' \
            "$service" "$pid" "$start" "$binary" "$(stat -Lc '%d:%i' "/proc/$pid/exe")"
    done
    # Keep the administrator's simulator selection in place until the package's
    # pre-removal hook has stopped the controller and its recovery process.
    policy_transaction candidate-erase remove_pkg isg
    for service in isgd isg-sim; do
        pid=${pids[$service]}
        if [[ -e /proc/$pid/stat ]]; then
            if current=$(process_start "$pid" 2>/dev/null); then
                [[ $current != "${starts[$service]}" ]] || fail "original $service PID $pid survived removal"
            elif [[ -e /proc/$pid/stat ]]; then
                fail "could not establish whether original $service PID $pid exited"
            fi
        fi
    done
    for service in isgd.service isg-sim.service isg-compute.socket isg-plugin-labpsu.service; do
        rc=0
        state=$(systemctl is-active "$service") || rc=$?
        [[ ( $rc = 3 || $rc = 4 ) && ( $state = inactive || $state = unknown ) ]] ||
            fail "$service remained in state $state (systemctl $rc)"
    done
    check_compute_stopped
    for file in /run/isg/isgd.sock /run/isg/isgd.sock.lock /run/isg-sim/device.sock \
            /run/isg/plugin-labpsu/provider.sock /run/isg /run/isg-sim "$compute_socket" /run/isg-compute \
            /etc/systemd/system/isg-plugin-labpsu.service /run/systemd/system/isg-plugin-labpsu.service \
            "${unit%/*}/isg-plugin-labpsu.service"; do
        [[ ! -e $file && ! -L $file ]] || fail "$file survived active package removal"
    done
    cmp -- "$root/packaging/systemd/sim.conf" "$dropin"
    remove_test_dropin
    units=$(systemctl list-unit-files --no-legend --no-pager)
    if awk '$1 ~ /^(isgd|isg-sim|isg-plugin-labpsu|isg-compute@)\.service$|^isg-compute\.socket$/ {print; found=1} END {exit !found}' <<< "$units"; then
        fail "systemd still has an installed ISG unit"
    fi
    echo "Active removal stopped the original processes and cleared public and private sockets and unit registrations."
}
if [[ -n $previous ]]; then
    if [[ ${#new_packages[@]} = 2 ]]; then install_pkg "$gui"; fi
    if [[ $mode = --enforcing && $baseline_version = 0.2.0 ]]; then policy_transaction compat-before-rollback install_compat; fi
    if [[ -n $mode ]]; then
        start_installed_sim
        verify_active_sim
        systemctl is-active --quiet isg-compute.socket
    fi
    policy_transaction baseline-downgrade downgrade_pkg "${old_packages[@]}"
    verify_installed isg "$previous"
    case "$baseline_version" in
        0.2.0|0.3.0)
            if [[ $baseline_version = 0.3.0 ]]; then
                sha256sum --quiet --check "$work/previous-provider.sha256"
            else
                [[ ! -e $provider_helper && ! -L $provider_helper ]] || fail "0.3 provider helper survived downgrade to 0.2"
            fi
            for file in "$worker" "$compute_socket" "${unit%/*}/isg-compute.socket" "${unit%/*}/isg-compute@.service" "$video_template" "$video_doc"; do
                [[ ! -e $file && ! -L $file ]] || fail "0.4 compute payload survived downgrade: $file"
            done
            if [[ -n $mode ]]; then
                check_compute_stopped
                verify_active_sim
                clear_dropin
            fi
            ;;
        0.4.0)
            sha256sum --quiet --check "$work/previous-provider.sha256"
            sha256sum --quiet --check "$work/previous-worker.sha256"
            for file in "${unit%/*}/isg-compute.socket" "${unit%/*}/isg-compute@.service"; do
                [[ -f $file && ! -L $file ]] || fail "0.4 compute unit missing after downgrade: $file"
            done
            for file in "$video_template" "$video_doc"; do
                [[ ! -e $file && ! -L $file ]] || fail "0.5 compute video drop-in survived downgrade to 0.4: $file"
            done
            [[ $(id -u isg-compute) = "$compute_uid" && $(id -g isg-compute) = "$compute_gid" && $(getent group isg-compute | cut -d: -f3) = "$compute_gid" ]] ||
                fail "compute UID/GID changed across downgrade"
            if [[ -n $mode ]]; then
                verify_active_sim
                systemctl is-active --quiet isg-compute.socket || fail "0.4 compute listener did not remain active after downgrade"
                [[ -S $compute_socket ]] || fail "0.4 compute socket missing after downgrade"
                clear_dropin
            fi
            ;;
        *)
            fail "unsupported baseline $baseline_version"
            ;;
    esac
    if [[ ${#old_packages[@]} = 2 ]]; then
        verify_installed isg-gui "$previous_gui"
        remove_pkg isg-gui
    fi
    sha256sum --quiet --check "$work/retained.sha256"
    check_config_owner
    profile_probe verify
    state_checksums > "$work/retained.sha256"
    policy_transaction baseline-erase remove_pkg isg
    if [[ $compat_active = 1 ]]; then policy_transaction compat-after-rollback remove_compat; fi
    verify_removed
    # The main E2E used the upgraded installation. Exercise a fresh core install too.
    policy_transaction candidate-fresh-install install_pkg "$core"
    verify_installed isg "$core"
    [[ $(id -u isg-compute) = "$compute_uid" && $(id -g isg-compute) = "$compute_gid" ]] || fail "compute UID/GID changed across reinstall"
    verify_policy
    [[ ! -e /usr/bin/isg-gui ]]
    sha256sum --quiet --check "$work/retained.sha256"
fi
if [[ -n $mode ]]; then remove_running_core; else remove_pkg isg; fi
verify_removed
if [[ -n $previous ]]; then
    printf 'Verified v%s upgrade and downgrade, retained profile, simulator and administrator state, and fresh core installation.\n' "$baseline_version"
fi
if [[ $mode = --enforcing ]]; then
    check_compat_absent
    if [[ -n $audit_dbus ]]; then
        wait_for_dbus_policyload "$(python3 -B scripts/test-package-audit.py --policy-sequence)" || audit_ok=0
    fi
    auditctl -m "$audit_tag-end"
    capture_audit "$audit_tag-end" "$audit_dir/lifecycle.audit"
    lost_after=$(auditctl -s | awk '$1 == "lost" {print $2}')
    audit_args=(--lost-start "$lost_before" --lost-end "$lost_after" --receipt "$audit_dir/lifecycle.json" --candidate-version "$candidate_version")
    if [[ -n $baseline_version ]]; then audit_args+=(--baseline-version "$baseline_version"); fi
    if [[ -n $audit_dbus ]]; then audit_args+=(--rocky8-dbus "$audit_dbus"); fi
    python3 -B scripts/test-package-audit.py "$audit_tag-begin" "$audit_tag-end" "${audit_args[@]}" < "$audit_dir/lifecycle.audit" || audit_ok=0
    [[ $audit_ok = 1 ]] || fail "runtime or full lifecycle audit failed; complete raw records in $audit_dir"
fi
printf 'Verified core installation, runtime and removal: %s\n' "$core"
