#!/usr/bin/env bash
# Run on a disposable enforcing host with the installed simulator units active.
set -euo pipefail
export LC_ALL=C
fail() { echo "SELinux client check: $*" >&2; exit 1; }
if [[ $# != 2 ]]; then
    echo "Usage: bash packaging/selinux/check-client.sh MONITOR_ACCOUNT ADMIN_ACCOUNT" >&2
    exit 2
fi
[[ $EUID = 0 && $(getenforce) = Enforcing ]] || fail "requires root on an Enforcing host"
monitor_uid=$(id -u -- "$1")
admin_uid=$(id -u -- "$2")
[[ $monitor_uid != 0 && $admin_uid != 0 && $monitor_uid != "$admin_uid" ]] ||
    fail "two distinct ordinary accounts are required"

check_type() {
    local context
    context=$(stat -c %C -- "$1")
    [[ $context = *:"$2":* ]] || fail "$1 has context $context, expected type $2"
    matchpathcon -V "$1"
}
check_type /usr/sbin/isgd isgd_exec_t
check_type /usr/bin/isg-sim isg_sim_exec_t
check_type /usr/bin/isgctl bin_t
check_type /usr/bin/isg-gui bin_t
check_type /run/isg isgd_runtime_t
check_type /run/isg/isgd.sock isgd_socket_t
check_type /run/isg-sim/device.sock isg_sim_runtime_t
for unit in isgd.service:isgd_t isg-sim.service:isg_sim_t; do
    systemctl is-active --quiet "${unit%:*}"
    pid=$(systemctl show -p MainPID --value "${unit%:*}")
    [[ $pid =~ ^[1-9][0-9]*$ ]] || fail "no main PID for ${unit%:*}"
    context=$(tr -d '\0' < "/proc/$pid/attr/current")
    [[ $context = *:"${unit#*:}":* ]] || fail "${unit%:*} runs as $context"
done

check_client() {
    local account=$1 role=$2 identity context
    context=$(runuser -u "$account" -- id -Z)
    printf '%s (%s) runs in %s\n' "$account" "$role" "$context"
    identity=$(runuser -u "$account" -- timeout 10 /usr/bin/isgctl \
        --socket /run/isg/isgd.sock --json whoami)
    python3 -B -c '
import json, sys
identity = json.load(sys.stdin)
role = sys.argv[1]
if (identity.get("sim_mode") is not True or identity.get("effective_role") != role
        or identity.get("can_write") is not (role == "administrator")):
    sys.exit("Unexpected simulator identity: {!r}".format(identity))
' "$role" <<< "$identity"
    runuser -u "$account" -- python3 -B -c '
import errno, socket, sys
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
    client.settimeout(3)
    try:
        client.connect("/run/isg-sim/device.sock")
    except OSError as exc:
        if exc.errno not in (errno.EACCES, errno.EPERM):
            raise
    else:
        sys.exit("Ordinary account connected directly to private simulator socket")
'
}
check_client "$1" monitor
check_client "$2" administrator
echo "Both ordinary accounts reached the public simulator-mode daemon with their configured roles."

# A workstation acceptance run also exercises the installed GUI against the
# labeled system socket while the confined daemon and both test accounts exist.
display=${ISG_SELINUX_GUI_DISPLAY:-}
if [[ -n $display ]]; then
    case "$display" in x11|wayland) ;; *) fail "expected x11 or wayland" ;; esac
    systemctl is-active --quiet auditd.service || fail "workstation check requires active auditd"
    [[ -r /var/log/audit/audit.log ]] || fail "audit log is unavailable"
    audit_status=$(auditctl -s)
    grep -Eq '^enabled[[:space:]]+[12]$' <<< "$audit_status" || fail "kernel auditing is off"
    started=$(date +%T)
    scratch=$(mktemp -d)
    trap 'rm -rf -- "$scratch"' EXIT
    chmod 0711 "$scratch"
    check_window() {
        local account=$1 role=$2 userdir="$scratch/$1" group output
        group=$(id -gn -- "$account")
        install -d -m 0700 -o "$account" -g "$group" "$userdir" "$userdir/runtime" "$userdir/tmp"
        local app=(/usr/bin/isg-gui --socket /run/isg/isgd.sock --smoke-frames 48)
        local window=()
        if [[ $display == wayland ]]; then
            window=(dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 1280x800 --)
        else
            window=(xvfb-run -a -s '-screen 0 1280x800x24 +extension GLX')
        fi
        output=$(runuser -u "$account" -- env -i PATH=/usr/bin:/bin HOME="$userdir" \
            XDG_RUNTIME_DIR="$userdir/runtime" TMPDIR="$userdir/tmp" GSETTINGS_BACKEND=memory \
            LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe timeout 150 "${window[@]}" "${app[@]}")
        python3 -B -c '
import json, sys
receipts = [json.loads(s) for s in sys.stdin if s.lstrip().startswith("{")]
window, = [s for s in receipts if s.get("event") == "isg-gui-smoke"]
print(json.dumps(window, sort_keys=True))
admin = sys.argv[1] == "administrator"
assert window["connected"] and window["identity"]["sim_mode"] and window["device"] and window["uuid"]
assert window["can_write"] is admin and window["identity"]["effective_role"] == sys.argv[1]
assert window["frames"] == 48 and min(window["pixels"]) >= 240 and window["backend"] == "Glow"
assert "llvmpipe" in window["renderer"].lower()
' "$role" <<< "$output"
    }
    check_window "$1" monitor
    check_window "$2" administrator
    matches=$(ausearch --input-logs --start "$started" -m AVC,USER_AVC -c isg-gui </dev/null 2>&1) && fail "GUI AVC: $matches"
    [[ $? = 1 && $matches == *'<no matches>'* ]] || fail "unable to verify the GUI audit interval: $matches"
    printf 'Installed %s GUI received both roles on the confined daemon; zero GUI AVCs.\n' "$display"
fi
