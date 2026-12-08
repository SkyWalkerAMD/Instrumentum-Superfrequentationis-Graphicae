#!/usr/bin/env bash
# Exercise the documented v2 replay provider on a disposable installed system.
set -euo pipefail
export LC_ALL=C
[[ $EUID = 0 && $(cat /proc/1/comm) = systemd ]] || exit 2
if [[ $# != 0 && ( $# != 3 || $1 != --steady-audit ) ]]; then exit 2; fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
cli=(/usr/bin/isgctl --socket /run/isg/isgd.sock --json)
"${cli[@]}" whoami | python3 -B -c 'import json,sys; assert json.load(sys.stdin)["sim_mode"] is True'
name=isg-labpsu
unit=isg-plugin-labpsu.service
fragment=/etc/systemd/system/$unit
input=/etc/isg/plugin-input/labpsu
manifest=/etc/isg/plugins/labpsu.json
dropin=/run/systemd/system/isgd.service.d/91-package-provider.conf
helper=/usr/libexec/isg/plugins/isgctl
for path in "$fragment" "/usr/lib/systemd/system/$unit" "/run/systemd/system/$unit" "$input" "$manifest" "$dropin"; do
    if [[ -e $path || -L $path ]]; then echo "Provider test fixture already exists: $path" >&2; exit 1; fi
done
if getent passwd "$name" >/dev/null || getent group "$name" >/dev/null; then
    echo "Provider test account or group already exists." >&2
    exit 1
fi
work=$(mktemp -d -- /run/isg-provider-test.XXXXXXXX)
dirs=()
mail=()
group_created=0
user_created=0
reconfigured=0
observer=
cleanup() {
    local rc=$? path i
    trap - EXIT
    set +e
    if [[ -n $observer ]]; then
        if [[ -r /proc/$observer/status ]] &&
                awk -v parent="$$" '$1 == "PPid:" {child = ($2 == parent)} END {exit !child}' "/proc/$observer/status"; then
            kill -TERM "$observer" 2>/dev/null || :
        fi
        wait "$observer" 2>/dev/null || :
    fi
    if [[ $reconfigured = 1 ]]; then
        systemctl stop isgd.service || rc=1
        systemctl stop "$unit" || rc=1
    fi
    rm -f -- "$manifest" "$fragment" "$dropin" "$input/normal.jsonl" || rc=1
    for ((i=${#dirs[@]}-1; i>=0; i--)); do rmdir -- "${dirs[i]}" || rc=1; done
    systemctl daemon-reload || rc=1
    if [[ $reconfigured = 1 ]]; then systemctl start isgd.service || rc=1; fi
    for path in "${mail[@]}"; do
        if [[ -f $path && ! -L $path && ! -s $path && $(stat -c %U -- "$path") = "$name" ]]; then
            rm -f -- "$path" || rc=1
        fi
    done
    if [[ $user_created = 1 ]]; then userdel "$name" || rc=1; fi
    if [[ $group_created = 1 ]] && getent group "$name" >/dev/null; then groupdel "$name" || rc=1; fi
    rm -rf -- "$work" || rc=1
    exit "$rc"
}
trap cleanup EXIT
for path in /var/mail/"$name" /var/spool/mail/"$name"; do
    if [[ ! -e $path && ! -L $path ]]; then mail+=("$path"); fi
done
groupadd --system "$name"
group_created=1
useradd --system --no-user-group --gid "$name" --no-create-home --shell /sbin/nologin "$name"
user_created=1
for path in /etc/isg /etc/isg/plugin-input /etc/isg/plugins "${dropin%/*}"; do
    if [[ ! -d $path ]]; then mkdir -m0755 -- "$path"; dirs+=("$path"); fi
done
install -d -o root -g "$name" -m0750 "$input"
dirs+=("$input")
/usr/bin/isg-sim hid-replay --scenario normal --output "$work/normal.jsonl"
install -o root -g "$name" -m0640 "$work/normal.jsonl" "$input/normal.jsonl"
python3 -B "$root/docs/examples/labpsu-manifest.py" > "$work/labpsu.json"
install -m0644 "$work/labpsu.json" "$manifest"
install -m0644 "$root/docs/examples/$unit" "$fragment"
cat > "$dropin" <<'UNIT'
[Service]
ExecStart=
ExecStart=/usr/sbin/isgd $ISG_BACKEND_ARGS --plugin-manifest /etc/isg/plugins/labpsu.json
UNIT
enforcing=0
if command -v getenforce >/dev/null && [[ $(getenforce) = Enforcing ]]; then
    enforcing=1
    restorecon /etc/isg /etc/isg/plugin-input /etc/isg/plugins "$manifest" "$fragment" "$helper"
    restorecon -R "$input"
fi
systemctl daemon-reload
reconfigured=1
if [[ $enforcing = 1 && $# = 3 && -s $3/rocky8-dbus-identity.json ]]; then
    python3 -B "$root/tests/installed_provider_stop.py" observe "$3" &
    observer=$!
    deadline=$((SECONDS + 30))
    until [[ -f $3/stop-observer.ready ]]; do
        if ! kill -0 "$observer" 2>/dev/null || (( SECONDS >= deadline )); then
            echo 'The system bus observer did not confirm its subscription.' >&2
            exit 1
        fi
        sleep 0.1
    done
fi
systemctl restart isgd.service
deadline=$((SECONDS + 90))
until "${cli[@]}" plugin register --provider labpsu > "$work/registration.json" 2>/dev/null; do
    (( SECONDS < deadline )) || { echo "Provider registration did not become ready." >&2; exit 1; }
    sleep 0.2
done
while :; do
    "${cli[@]}" plugin status --provider labpsu > "$work/health.json"
    if python3 -B -c '
import json,sys
h = json.load(sys.stdin)
sys.exit(0 if h["provider"] == "labpsu" and h["protocol_version"] == 2 and h["online"] and h["stale"]
         and h["source_count"] == 16 and h["last_poll_mono_ns"] is not None else 1)
' < "$work/health.json"; then break; fi
    if (( SECONDS >= deadline )); then
        cat "$work/health.json" >&2
        journalctl -b --no-pager -n 40 -u isgd.service -u "$unit" >&2
        exit 1
    fi
    sleep 0.3
done
pid=$(systemctl show "$unit" --property=MainPID --value)
[[ $pid =~ ^[1-9][0-9]*$ && /proc/$pid/exe -ef $helper ]]
uid=$(id -u "$name")
gid=$(id -g "$name")
awk -v uid="$uid" -v gid="$gid" '
    $1 == "Uid:" { user = ($2 == uid && $3 == uid && $4 == uid && $5 == uid) }
    $1 == "Gid:" { group = ($2 == gid && $3 == gid && $4 == gid && $5 == gid) }
    $1 == "CapEff:" { caps = ($2 ~ /^0+$/) }
    $1 == "NoNewPrivs:" { nnp = ($2 == "1") }
    $1 == "Seccomp:" { seccomp = ($2 == "2") }
    END { exit !(user && group && caps && nnp && seccomp) }
' "/proc/$pid/status"
if [[ $enforcing = 1 ]]; then
    controller_pid=$(systemctl show isgd.service --property=MainPID --value)
    [[ $controller_pid =~ ^[1-9][0-9]*$ && /proc/$controller_pid/exe -ef /usr/sbin/isgd ]]
    python3 -B "$root/packaging/selinux/check-provider-policy.py" --live-peers "$controller_pid" "$pid"
    [[ $(systemctl show "$unit" --property=MainPID --value) = "$pid" ]]
    [[ $(systemctl show isgd.service --property=MainPID --value) = "$controller_pid" ]]
    [[ $(stat -c %C /run/isg/plugin-labpsu/provider.sock) = *:isg_plugin_socket_t:* ]]
    [[ $(stat -c %C "$input/normal.jsonl") = *:isg_plugin_input_t:* ]]
    if [[ $# = 3 ]]; then
        python3 -B "$root/scripts/test-package-audit.py" --sample-runtime "$2" "$3" "$controller_pid" "$pid"
    fi
    if [[ -n $observer ]]; then
        python3 -B "$root/tests/installed_provider_stop.py" exercise "$2" "$3" "$controller_pid" "$pid" "$unit"
        wait "$observer"
        observer=
    fi
fi
cat "$work/health.json"
echo "Installed v2 provider served 16 bound synthetic HID sources under its approved process identity."
