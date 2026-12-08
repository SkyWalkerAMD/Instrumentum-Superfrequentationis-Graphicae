#!/usr/bin/env bash
# Linux, Python 3, and a login with isg-admin membership or root.
# Installed binaries: bash docs/examples/sim-v04.sh
# Cargo build: ISG_BINDIR=/path/to/target/debug bash docs/examples/sim-v04.sh
set -euo pipefail
umask 077

if [[ -n ${ISG_BINDIR:-} ]]; then
    sim=$ISG_BINDIR/isg-sim
    daemon=$ISG_BINDIR/isgd
    ctl=$ISG_BINDIR/isgctl
    [[ -x $ISG_BINDIR/isg-compute-worker ]] || {
        echo "Missing $ISG_BINDIR/isg-compute-worker beside isgd" >&2
        exit 1
    }
else
    sim=$(type -P isg-sim || echo /usr/bin/isg-sim)
    daemon=$(type -P isgd || echo /usr/sbin/isgd)
    ctl=$(type -P isgctl || echo /usr/bin/isgctl)
fi
for program in "$sim" "$daemon" "$ctl"; do
    [[ -x $program ]] || { echo "Missing executable $program" >&2; exit 1; }
done

exec python3 -I -B - "$sim" "$daemon" "$ctl" <<'PY'
import contextlib
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

sim, daemon, ctl = sys.argv[1:]


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def read_json(argv):
    return json.loads(subprocess.check_output(argv, timeout=15))


@contextlib.contextmanager
def serving(argv, socket):
    process = subprocess.Popen(argv, stdout=sys.stderr, start_new_session=True)
    try:
        deadline = time.monotonic() + 15
        while not socket.is_socket():
            require(process.poll() is None, f"{argv[0]} exited before creating {socket}")
            require(time.monotonic() < deadline, f"Timed out waiting for {socket}")
            time.sleep(0.05)
        yield
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                # This group contains only the service we launched and its children.
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)
                raise SystemExit(f"{argv[0]} exceeded its shutdown deadline")
        require(process.returncode in (0, -signal.SIGTERM),
                f"{argv[0]} exited with status {process.returncode}")


def fixture(socket):
    snapshot = read_json([sim, "inspect", "--socket", socket])
    require(snapshot["family"] == "modern-pair", "Unexpected simulator fixture")
    devices = {}
    for device in snapshot["devices"]:
        settings = {k: device[k] for k in
                    ("uuid", "device_epoch", "power_limit_mw", "fans", "settings", "memory_lock")}
        settings["curve"] = {k: device["scanner"][k] for k in
                             ("offsets_mhz", "lock", "offset_requests", "restore_writes")}
        devices[device["bdf"]] = settings
    return snapshot["boot_id"], devices, snapshot["writes"]


def example(control, devices):
    cli = [ctl, "--sim", "--json", "--socket", control]
    # whoami is a legacy read-only command. Explicit sockets also override ISG_SOCKET.
    identity = read_json([ctl, "--json", "--socket", control, "whoami"])
    require(identity["sim_mode"] is True, "Private control daemon did not select simulation")
    require(identity["can_write"] is True, "Stress start/cancel requires isg-admin or root")
    observations = read_json(cli + ["telemetry", "gpu"])
    require(observations["simulated"] is True, "Telemetry is missing its simulation marker")

    inventory = []
    for gpu in observations["devices"]:
        binding = gpu["binding"]
        require(type(binding["generation"]) is int and binding["generation"] > 0,
                "Missing device generation")
        # Show one observed stream for each reported status on each GPU. Preserve nulls and units.
        by_status = {}
        for reading in gpu["readings"]:
            key = reading["key"]
            require(key["unit"] and key["device_id"] in (binding["bdf"], binding["uuid"]),
                    "Unscoped GPU reading or missing unit")
            by_status.setdefault(reading["status"], reading)
        require(by_status, f"No readings for {binding['bdf']}")
        inventory.append(dict(binding=binding, provider=gpu["provider"], readings=list(by_status.values())))
    vendors = {gpu["binding"]["vendor"] for gpu in inventory}
    require({"amd", "nvidia"} <= vendors, "Simulator did not enumerate both AMD and NVIDIA")
    target = next((gpu["binding"] for gpu in inventory if gpu["binding"]["vendor"] == "nvidia"
                   and gpu["binding"]["bdf"] in devices), None)
    require(target is not None, "No observed NVIDIA GPU belongs to the independent fixture")
    require(target["uuid"] == devices[target["bdf"]]["uuid"], "Fixture and observed UUID disagree")

    def run(workload, minimum, timeout_ms, cancel=False):
        def request(action, arguments, run_id=None):
            reply = read_json(cli + ["stress", action, "--device", target["bdf"]] + arguments)
            require(reply["simulated"] is True and reply["backend"] == "simulator",
                    f"{action} returned a different backend")
            require(reply["binding"] == target and reply["workload"] == workload
                    and reply["expected_min_work"] == minimum, f"{action} returned a different plan")
            returned_id = reply["run_id"]  # Python JSON integers preserve the complete u64.
            require(type(returned_id) is int and 0 < returned_id < 2**64
                    and (run_id is None or returned_id == run_id), f"{action} returned a different run ID")
            require(all(reply[k] is None for k in ("measurement", "vram_gib_s", "interconnect_gb_s")),
                    "A synthetic run reported measured bandwidth")
            return reply

        state = request("start", ["--workload", workload, "--expected-min-work", str(minimum),
                                  "--timeout-ms", str(timeout_ms), "--seed", "42"])
        run_id = state["run_id"]
        lookup = ["--run-id", str(run_id)]
        if cancel:
            require(state["termination_reason"] is None, "Long run ended before cancellation")
            state = request("cancel", lookup, run_id)
        deadline = time.monotonic() + 20
        while state["termination_reason"] is None:
            require(time.monotonic() < deadline, f"Timed out waiting for run {run_id}")
            time.sleep(0.05)
            state = request("status", lookup, run_id)

        # A successful isgctl exit only confirms the RPC. Check the terminal verdict and counts.
        compared = state["completed_work"]
        require(type(compared) is int and compared >= 0 and state["data_errors"] == 0,
                f"Run {run_id} returned invalid work or mismatches")
        if cancel:
            valid = state["termination_reason"] == "cancelled" and compared < minimum and state["passed"] is False
        else:
            valid = state["termination_reason"] == "completed" and compared >= minimum and state["passed"] is True
        require(valid, f"Unexpected terminal result: {state}")
        time.sleep(0.1)
        require(request("status", lookup, run_id) == state, f"Terminal status changed for run {run_id}")
        return state

    completed = run("vram", 4096, 10000)
    cancelled = run("interconnect", 268435456, 60000, cancel=True)
    require(completed["run_id"] != cancelled["run_id"], "Two starts returned the same run ID")
    return dict(simulated=True, devices=inventory, completed=completed, cancelled=cancelled)


def interrupted(signum, _frame):
    raise SystemExit(128 + signum)


for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGTERM):
    signal.signal(sig, interrupted)
base = os.environ.get("TMPDIR") or os.environ.get("XDG_RUNTIME_DIR") or "/tmp"
with tempfile.TemporaryDirectory(prefix="isg-v04-", dir=base) as directory:
    root = Path(directory).resolve()
    equipment, control = root / "device.sock", root / "control.sock"
    os.environ["ISG_SOCKET"] = str(control)
    os.environ["DBUS_SYSTEM_BUS_ADDRESS"] = "unix:path=" + str(root / "no-system-bus")
    with serving([sim, "serve", "--family", "modern-pair", "--driver", "570",
                  "--socket", equipment, "--state-dir", root / "equipment"], equipment):
        boot, before, initial_writes = fixture(equipment)
        require(initial_writes == [], "Fresh simulator already records device writes")
        with serving([daemon, "--sim", "--sim-socket", equipment, "--socket", control,
                      "--runtime-dir", root, "--state-dir", root / "control"], control):
            report = example(control, before)
        final_boot, after, final_writes = fixture(equipment)
        require(final_boot == boot and after == before, "Fixture settings or device identity changed")
        require(final_writes == [], "The simulator recorded a device write during the demo")
        report["fixture"] = dict(family="modern-pair", verified_device_settings=sorted(after),
                                 writes_before=len(initial_writes), writes_after=len(final_writes))
print(json.dumps(report, indent=2))
PY
