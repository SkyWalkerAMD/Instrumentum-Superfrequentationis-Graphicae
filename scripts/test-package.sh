#!/usr/bin/env bash
# Installs and removes ISG on a fresh, disposable test system.
set -euo pipefail
export LC_ALL=C DEBIAN_FRONTEND=noninteractive

fail() { echo "Package test: $*" >&2; exit 1; }
if [[ $# -lt 3 || $# -gt 4 ]]; then
    echo "Usage: sudo bash scripts/test-package.sh deb|rpm RELEASE_DIRECTORY PACKAGE [--systemd|--enforcing]" >&2
    exit 2
fi
[[ $EUID = 0 ]] || fail "package installation and removal require root"
kind=$1
bindir=$(realpath -- "$2")
package=$(realpath -- "$3")
mode=${4:-}
case "$mode" in ""|--systemd|--enforcing) ;; *) fail "unknown mode $mode" ;; esac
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
[[ ! -e /usr/sbin/isgd && ! -e /usr/bin/isg-sim && ! -e /usr/bin/isgctl ]] || fail "use a fresh test system"
if [[ -n $mode ]]; then
    [[ $(cat /proc/1/comm) = systemd ]] || fail "systemd must be PID 1"
fi
if [[ $mode = --enforcing ]]; then
    [[ $kind = rpm && $(getenforce) = Enforcing ]] || fail "requires an enforcing SELinux RPM host"
fi

# Units with PrivateTmp must be able to execute the installed binaries.
work=$(mktemp -d /run/isg-package-test.XXXXXXXX)
chmod 0755 "$work"
marker=
dropin=
cleanup() {
    if [[ -n $dropin && -f $dropin ]]; then
        systemctl stop isgd.service isg-sim.service
        rm -f -- "$dropin"
        systemctl daemon-reload
    fi
    if [[ -n $marker ]]; then rm -f -- "$marker"; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
policy_installed() {
    awk '$1 == 200 && $2 == "isg" { found = 1 } END { exit !found }' <<< "$1"
}
case "$kind" in
    deb)
        [[ $(dpkg-deb -f "$package" Package) = isg ]]
        if [[ $offline = 1 ]]; then
            dpkg -i "$package"
            apt-get check
        else
            apt-get -y install "$package"
        fi
        [[ $(dpkg-query -W -f='${Status}' isg) = "install ok installed" ]]
        paths=$(dpkg-query -L isg)
        ;;
    rpm)
        [[ $(rpm -qp --queryformat '%{NAME}' "$package") = isg ]]
        dnf -y "${dnf_options[@]}" --setopt=tsflags= install "$package"
        rpm -V isg
        paths=$(rpm -ql isg)
        policies=$(semodule -s targeted -lfull)
        policy_installed "$policies" || fail "targeted policy module missing after install"
        ;;
    *) fail "unknown package family $kind" ;;
esac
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
    ln -s -- "$file" "$work/$name"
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
ISG_BINDIR="$work" bash tests/run-e2e.sh
if [[ -n $mode ]]; then
    if systemctl is-active --quiet isgd.service || systemctl is-active --quiet isg-sim.service; then
        fail "package started a controller or simulator at install"
    fi
    if systemctl is-enabled --quiet isgd.service; then fail "package enabled the controller at install"; fi
    systemd-analyze verify "$unit" "${unit%/*}/isg-sim.service"
    test_dropin=/run/systemd/system/isgd.service.d/90-package-test.conf
    [[ ! -e $test_dropin ]] || fail "package test override already exists"
    install -Dm0644 -- "$sim_template" "$test_dropin"
    dropin=$test_dropin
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
    ISG_BINDIR="$work" bash tests/run-installed-unit-e2e.sh
    systemctl stop isgd.service isg-sim.service
    rm -f -- "$dropin"
    dropin=
    systemctl daemon-reload
    ISG_BINDIR="$work" bash tests/run-systemd-e2e.sh
fi
case "$kind" in
    deb) apt-get -y "${apt_options[@]}" purge isg ;;
    rpm)
        dnf -y "${dnf_options[@]}" --setopt=clean_requirements_on_remove=False remove isg
        policies=$(semodule -s targeted -lfull)
        if policy_installed "$policies"; then fail "policy module survived removal"; fi
        ;;
esac
for file in /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim "$unit" "${unit%/*}/isg-sim.service" "$rule" "$sim_template" "$sim_doc"; do
    [[ ! -e $file && ! -L $file ]] || fail "$file survived removal"
done
[[ -f $marker ]]
getent group isg-admin >/dev/null
printf 'Verified package installation, runtime and removal: %s\n' "$package"
