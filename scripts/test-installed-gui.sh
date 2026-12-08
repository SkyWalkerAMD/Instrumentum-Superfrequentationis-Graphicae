#!/usr/bin/env bash
# Render the installed GUI against the packaged simulator under both caller roles.
set -euo pipefail
export LC_ALL=C
if [[ $# != 3 || $EUID != 0 ]]; then
    echo "Usage: sudo bash scripts/test-installed-gui.sh MONITOR_ACCOUNT ADMIN_ACCOUNT x11|wayland|both" >&2
    exit 2
fi
monitor=$1
admin=$2
case "$3" in
    x11|wayland) displays=("$3") ;;
    both) displays=(x11 wayland) ;;
    *) echo "Expected x11, wayland or both." >&2; exit 2 ;;
esac
monitor_uid=$(id -u -- "$monitor")
admin_uid=$(id -u -- "$admin")
[[ $monitor_uid != 0 && $admin_uid != 0 && $monitor_uid != "$admin_uid" ]]
systemctl is-active --quiet isgd.service
systemctl is-active --quiet isg-sim.service
scratch=$(mktemp -d -- /run/isg-installed-gui.XXXXXXXX)
trap 'rm -rf -- "$scratch"' EXIT
chmod 0711 "$scratch"

check_window() {
    local display=$1 account=$2 role=$3 userdir="$scratch/$1-$2" group output
    group=$(id -gn -- "$account")
    install -d -m 0700 -o "$account" -g "$group" "$userdir" "$userdir/runtime" "$userdir/tmp"
    local window=()
    if [[ $display = wayland ]]; then
        window=(dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 1280x800 --)
    else
        window=(xvfb-run -a -s '-screen 0 1280x800x24 +extension GLX')
    fi
    output=$(runuser -u "$account" -- env -i PATH=/usr/bin:/bin HOME="$userdir" \
        XDG_SESSION_TYPE="$display" XDG_RUNTIME_DIR="$userdir/runtime" TMPDIR="$userdir/tmp" \
        GSETTINGS_BACKEND=memory LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe \
        timeout 150 "${window[@]}" sh -eu -c '
            if [ "$1" = wayland ]; then
                test -n "${WAYLAND_DISPLAY:-}"
                case "$WAYLAND_DISPLAY" in /*) sock=$WAYLAND_DISPLAY ;; *) sock=$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY ;; esac
                test -S "$sock"
                unset DISPLAY
            else
                test -n "${DISPLAY:-}"
                unset WAYLAND_DISPLAY WAYLAND_SOCKET
            fi
            printf "ISG_DISPLAY_PROTOCOL=%s\n" "$1"
            exec /usr/bin/isg-gui --socket /run/isg/isgd.sock --smoke-frames 48
        ' isg-installed-window "$display")
    python3 -B -c '
import json, sys
lines = sys.stdin.read().splitlines()
receipts = [json.loads(s) for s in lines if s.lstrip().startswith("{")]
window, = [s for s in receipts if s.get("event") == "isg-gui-smoke"]
role, display = sys.argv[1:3]
assert [s for s in lines if s.startswith("ISG_DISPLAY_PROTOCOL=")] == ["ISG_DISPLAY_PROTOCOL=" + display]
assert window["connected"] and window["identity"]["sim_mode"] and window["device"] and window["uuid"]
assert window["can_write"] is (role == "administrator") and window["identity"]["effective_role"] == role
assert window["frames"] == 48 and min(window["pixels"]) >= 240 and window["backend"] == "Glow"
assert "llvmpipe" in window["renderer"].lower()
window["display_protocol"] = display
print(json.dumps(window, sort_keys=True))
' "$role" "$display" <<< "$output"
}
for display in "${displays[@]}"; do
    check_window "$display" "$monitor" monitor
    check_window "$display" "$admin" administrator
done
