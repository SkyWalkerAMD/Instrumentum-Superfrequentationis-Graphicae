#!/usr/bin/env bash
# Installs and removes ISG on a fresh, disposable test system.
set -euo pipefail
export LC_ALL=C DEBIAN_FRONTEND=noninteractive

fail() { echo "Package test: $*" >&2; exit 1; }
if [[ $# -lt 4 ]]; then
    echo "Usage: sudo bash scripts/test-package.sh deb|rpm RELEASE_DIRECTORY CORE GUI [--upgrade-from OLD_CORE] [--systemd|--enforcing]" >&2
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
while [[ $# -gt 0 ]]; do
    case "$1" in
        --upgrade-from)
            [[ $# -ge 2 && -z $previous ]] || fail "expected one previous core package"
            previous=$(realpath -- "$2")
            shift 2 ;;
        --systemd|--enforcing)
            [[ -z $mode ]] || fail "select one systemd mode"
            mode=$1
            shift ;;
        *) fail "unknown option $1" ;;
    esac
done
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
[[ ! -e /usr/sbin/isgd && ! -e /usr/bin/isg-sim && ! -e /usr/bin/isgctl && ! -e /usr/bin/isg-gui ]] || fail "use a fresh test system"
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
        for name in isgd.service isg-sim.service; do
            [[ ! -e $prefix/$name && ! -e $prefix/$name.d ]] || fail "pre-existing service override for $name"
        done
    done
fi
if [[ $mode = --enforcing ]]; then
    [[ $kind = rpm && $(getenforce) = Enforcing ]] || fail "requires an enforcing SELinux RPM host"
fi

# Units with PrivateTmp must be able to execute the installed binaries.
work=$(mktemp -d /run/isg-package-test.XXXXXXXX)
chmod 0755 "$work"
marker=
dropin=
control_state=
sim_state=
created_users=()
created_mailboxes=()
clear_dropin() {
    if [[ -n $dropin ]]; then
        systemctl stop isgd.service isg-sim.service
        rm -f -- "$dropin"
        rmdir -- "${dropin%/*}"
        systemctl daemon-reload
        dropin=
    fi
}
cleanup() {
    local account file
    clear_dropin
    if [[ -n $marker ]]; then rm -f -- "$marker"; fi
    if [[ -n $control_state ]]; then rm -rf -- "$control_state"; fi
    if [[ -n $sim_state ]]; then rm -rf -- "$sim_state"; fi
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
install_pkg() {
    if [[ $kind = deb ]]; then
        if [[ $offline = 1 ]]; then
            dpkg -i "$1"
            apt-get check
        else
            apt-get -y install "$1"
        fi
    else
        dnf -y "${dnf_options[@]}" --setopt=tsflags= install "$1"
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
    find "$control_state" "$sim_state" -type f -print0 | sort -z | xargs -0 -r sha256sum
}
ln -s /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$work/"
if [[ -n $previous ]]; then
    if [[ $kind = deb ]]; then
        [[ $(dpkg-deb -f "$previous" Package) = isg && $(dpkg-deb -f "$previous" Version) = 0.1.0-* ]] || fail "expected the 0.1.0 core DEB"
    else
        [[ $(rpm -qp --qf '%{NAME} %{VERSION}' "$previous") = 'isg 0.1.0' ]] || fail "expected the 0.1.0 core RPM"
    fi
    install_pkg "$previous"
    verify_installed isg "$previous"
    control_state=$(mktemp -d /var/lib/isg/upgrade.XXXXXXXX)
    sim_state=$(mktemp -d /var/lib/isg-sim/upgrade.XXXXXXXX)
    profile_probe seed
    state_checksums > "$work/previous.sha256"
fi
install_pkg "$core"
verify_installed isg "$core"
check_notices isg CORE-NOTICES.txt "$core"
verify_policy
paths=$(installed_paths isg)
if [[ -n $previous ]]; then
    sha256sum --quiet --check "$work/previous.sha256"
    profile_probe verify
    state_checksums > "$work/retained.sha256"
fi
getent group isg-admin >/dev/null
for dir in /var/lib/isg /var/lib/isg-sim; do
    [[ $(stat -c '%a %U %G' "$dir") = "700 root root" ]]
done
marker=$(mktemp /var/lib/isg/.package-test.XXXXXXXX)
for name in isgd isgctl isg-sim; do
    file="/usr/bin/$name"
    if [[ $name = isgd ]]; then file=/usr/sbin/isgd; fi
    grep -Fxq -- "$file" <<< "$paths"
    cmp -- "$bindir/$name" "$file"
    env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list "$file"
done
unit=$(awk '/^\/(usr\/)?lib\/systemd\/system\/isgd\.service$/' <<< "$paths")
rule=$(awk '/^\/(usr\/)?lib\/udev\/rules\.d\/70-isg\.rules$/' <<< "$paths")
sim_template=/usr/share/isg/sim.conf
sim_doc=/usr/share/doc/isg/sim.conf
grep -Fxq -- "$sim_template" <<< "$paths"
[[ -f $unit && -f ${unit%/*}/isg-sim.service && -f $rule && -f $sim_template ]]
cmp -- packaging/systemd/isgd.service "$unit"
cmp -- packaging/systemd/isg-sim.service "${unit%/*}/isg-sim.service"
cmp -- packaging/udev/70-isg.rules "$rule"
cmp -- packaging/systemd/sim.conf "$sim_template"
if [[ -e $sim_doc || -L $sim_doc ]]; then cmp -- "$sim_template" "$sim_doc"; fi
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
    if [[ $mode = --enforcing ]]; then bash packaging/selinux/check-client.sh "$watcher" "$admin"; fi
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
    for file in /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$unit" "$rule" "$sim_template"; do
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
if [[ -n $mode ]]; then
    if systemctl is-active --quiet isgd.service || systemctl is-active --quiet isg-sim.service; then
        fail "package started a controller or simulator at install"
    fi
    if systemctl is-enabled --quiet isgd.service; then fail "package enabled the controller at install"; fi
    systemd-analyze verify "$unit" "${unit%/*}/isg-sim.service"
    test_dropin=/run/systemd/system/isgd.service.d/90-package-test.conf
    mkdir -- "${test_dropin%/*}"
    dropin=$test_dropin
    install -m0644 -- "$sim_template" "$dropin"
    systemctl daemon-reload
    systemctl start isgd.service
    for _ in {1..150}; do
        if [[ -S /run/isg/isgd.sock ]]; then break; fi
        sleep 0.1
    done
    systemctl is-active --quiet isgd.service
    systemctl is-active --quiet isg-sim.service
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
    clear_dropin
    ISG_BINDIR="$work" bash tests/run-systemd-e2e.sh
else
    gui_roundtrip
fi
verify_removed() {
    if [[ $kind = rpm ]]; then
        policies=$(semodule -s targeted -lfull)
        if policy_installed "$policies"; then fail "policy module survived removal"; fi
    fi
    for file in /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$unit" "${unit%/*}/isg-sim.service" "$rule" "$sim_template" "$sim_doc"; do
        [[ ! -e $file && ! -L $file ]] || fail "$file survived removal"
    done
    [[ -f $marker ]]
    getent group isg-admin >/dev/null
    if [[ -n $previous ]]; then sha256sum --quiet --check "$work/retained.sha256"; fi
}
remove_pkg isg
verify_removed
if [[ -n $previous ]]; then
    # The main E2E used the upgraded installation. Exercise a fresh core install too.
    install_pkg "$core"
    verify_installed isg "$core"
    verify_policy
    [[ ! -e /usr/bin/isg-gui ]]
    sha256sum --quiet --check "$work/retained.sha256"
    remove_pkg isg
    verify_removed
    printf 'Verified 0.1.0 upgrade of persisted simulator/profile data and fresh core installation.\n'
fi
printf 'Verified core installation, runtime and removal: %s\n' "$core"
