#!/usr/bin/env bash
# A complete run on two private simulator sockets. Keep the resulting files for offline replay.
set -euo pipefail
umask 077

run=$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/isg-v03.XXXXXXXX")
printf 'Demo files: %s\n' "$run"
export ISG_SOCKET="$run/control.sock"
gpu=0000:21:00.0  # Primary device in the bundled modern-pair fixture
daemon=$(command -v isgd || printf '%s\n' /usr/sbin/isgd)
sim_pid=
daemon_pid=
sim_socket_inode=
daemon_socket_inode=

unlink_demo_socket() {
    local socket=$1 original=$2
    if [[ -S $socket && -n $original ]] && [[ $(stat -c '%d:%i' -- "$socket") == "$original" ]]; then
        unlink -- "$socket"
    fi
}

stop_demo() {
    if [[ -n $daemon_pid ]]; then kill "$daemon_pid" 2>/dev/null || true; wait "$daemon_pid" || true; fi
    if [[ -n $sim_pid ]]; then kill "$sim_pid" 2>/dev/null || true; wait "$sim_pid" || true; fi
    unlink_demo_socket "$ISG_SOCKET" "$daemon_socket_inode"
    unlink_demo_socket "$run/device.sock" "$sim_socket_inode"
}
wait_socket() {
    local socket=$1 pid=$2 log=$3
    for ((i=0; i<200; i++)); do
        [[ -S $socket ]] && return 0
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    cat "$log" >&2
    return 1
}
trap stop_demo EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

isg-sim serve --driver 570 --family modern-pair --socket "$run/device.sock" \
    --state-dir "$run/hardware" >"$run/sim.log" 2>&1 &
sim_pid=$!
wait_socket "$run/device.sock" "$sim_pid" "$run/sim.log"
sim_socket_inode=$(stat -c '%d:%i' -- "$run/device.sock")
"$daemon" --sim --sim-socket "$run/device.sock" --socket "$ISG_SOCKET" \
    --state-dir "$run/control" >"$run/isgd.log" 2>&1 &
daemon_pid=$!
wait_socket "$ISG_SOCKET" "$daemon_pid" "$run/isgd.log"
daemon_socket_inode=$(stat -c '%d:%i' -- "$ISG_SOCKET")
isgctl --json whoami | python3 -c '
import json, sys
identity = json.load(sys.stdin)
if not (identity["sim_mode"] and identity["can_write"]):
    sys.exit("The private simulator requires a logged-in isg-admin member or root")'

isgctl --json record start --max-duration-secs 1800 --max-bytes 8388608
isgctl --json scan start --device "$gpu" >"$run/scan-start.json"
python3 - "$run" "$gpu" <<'PY'
import json
import pathlib
import subprocess
import sys
import time

directory = pathlib.Path(sys.argv[1])
with (directory / 'scan-start.json').open() as source:
    job_id = json.load(source)['job_id']
until = time.monotonic() + 600
while time.monotonic() < until:
    result = json.loads(subprocess.check_output(['isgctl', '--json', 'scan', 'status', '--device', sys.argv[2]]))
    if result['job_id'] != job_id:
        sys.exit('The selected scan job changed')
    if result['phase'] in ('completed', 'cancelled', 'aborted', 'restore_failed'):
        (directory / 'scan-result.json').write_text(json.dumps(result) + '\n', encoding='utf-8')
        if result['phase'] != 'completed' or not result['restored']:
            sys.exit('Scan ended in {} ({})'.format(result['phase'], result['reason']))
        if len(result['anchors']) != 4 or len(result['curve']['points']) != 256:
            sys.exit('The simulator returned an incomplete candidate')
        print('Quantum: {} MHz; confidence: {}%; anchors: {}'.format(
            result['quantum_mhz'], result['confidence_pct'], json.dumps(result['anchors'])))
        break
    time.sleep(0.25)
else:
    sys.exit('Timed out waiting for the scan (see isgd.log)')
PY

isgctl --json accept --sim | tee "$run/acceptance.json"
isgctl --json sim-scenario --device "$gpu" pin-imbalance
isgctl --json record stop --output "$run/telemetry.jsonl"
isgctl --json record replay "$run/telemetry.jsonl" --position-ns 0 >"$run/replay-first.json"
isg-sim hid-replay --scenario six-pin-imbalance --output "$run/hid.jsonl"
isgctl --json plugin verify-hid-replay "$run/hid.jsonl" | tee "$run/hid-report.json"
printf 'Offline desktop replay: isg-gui --replay %q\n' "$run/telemetry.jsonl"
