"""Release CLI, native desktop and independently observed simulated devices on Linux."""
import contextlib
import fcntl
import grp
import json
import math
import os
from pathlib import Path
import pty
import pwd
import select
import socket
import struct
import subprocess
import sys
import termios
import time

from support import A, card, command, equal, rig, stop, until


def passed(case, **details):
    print(json.dumps(dict(case=case, status="passed", **details)), flush=True)


@contextlib.contextmanager
def credentials():
    # Only the test processes get a different supplementary group list. No account is modified.
    command(["sudo", "-n", "true"])
    created = False
    try:
        group = grp.getgrnam("isg-admin")
    except KeyError:
        command(["sudo", "-n", "groupadd", "--system", "isg-admin"])
        created = True
        group = grp.getgrnam("isg-admin")
    try:
        primary = os.getgid()
        if primary == group.gr_gid:
            primary = pwd.getpwnam("nobody").pw_gid
        if os.getuid() == 0 or primary == group.gr_gid:
            raise RuntimeError("an ordinary uid and a primary gid outside isg-admin are required")
        common = ["sudo", "-n", "setpriv", "--reuid", str(os.getuid()), "--regid", str(primary),
                  "--no-new-privs", "--bounding-set=-all", "--inh-caps=-all", "--ambient-caps=-all"]
        admin = common + ["--groups", str(group.gr_gid), "--"]
        monitor = common + ["--clear-groups", "--"]
        for role, prefix in (("administrator", admin), ("monitor", monitor)):
            equal(int(command(prefix + ["id", "-u"])), os.getuid(), role + " ordinary uid")
            groups = [int(g) for g in command(prefix + ["id", "-G"]).split()]
            equal(group.gr_gid in groups, role == "administrator", role + " kernel groups")
        yield admin, monitor
    finally:
        if created and grp.getgrnam("isg-admin").gr_gid == group.gr_gid:
            command(["sudo", "-n", "groupdel", "isg-admin"])


class Peer:
    def __init__(self, fixture, prefix, binary=None):
        self.args = prefix + [binary or fixture.bin["isgctl"], "--socket", fixture.socket]

    def text(self, *args, rc=0):
        return command(self.args + list(args), rc=rc)

    def json(self, *args, rc=0):
        return json.loads(self.text("--json", *args, rc=rc))


def watchdog(fixture):
    """Read the same additive RPC used by the desktop; the legacy CLI status remains separate."""
    req = json.dumps(dict(jsonrpc="2.0", id=1, method="watchdog-status",
                          params=dict(device=A))).encode()
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(10)
        stream.connect(fixture.socket)
        stream.sendall(struct.pack("!I", len(req)) + req)
        with stream.makefile("rb") as reader:
            length, = struct.unpack("!I", reader.read(4))
            assert 0 < length <= 1024 * 1024
            reply = json.loads(reader.read(length))
    equal((reply["jsonrpc"], reply["id"], reply["result"]["device"]), ("2.0", 1, A),
          "watchdog identity")
    return reply["result"]


def watch_frames(peer, device, extra=()):
    text = peer.text("--json", "watch", "--device", A, "--count", "2", "--interval-ms", "50", *extra)
    assert "\x1b" not in text
    frames = [json.loads(line) for line in text.splitlines()]
    equal(len(frames), 2, "watch frame count")
    for f in frames:
        assert f["bus_epoch"] > 0 and f["frame_seq"] > 0
        assert any(s["device_id"] in (A, device["uuid"]) for s in f["samples"])
    equal(frames[0]["bus_epoch"], frames[1]["bus_epoch"], "stable subscription epoch")
    assert frames[1]["frame_seq"] >= frames[0]["frame_seq"]


def live_terminal(fixture):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 25, 115, 0, 0))
        original = termios.tcgetattr(slave)
        args = [fixture.bin["isgctl"], "--socket", fixture.socket, "watch", "--live",
                "--device", A, "--interval-ms", "50"]
        child = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave, start_new_session=True,
                                 preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0))
        output = bytearray()
        try:
            deadline = time.monotonic() + 30
            while b" samples" not in output:
                if time.monotonic() >= deadline or child.poll() is not None:
                    raise AssertionError("no live telemetry on PTY: " + repr(output[-1200:]))
                if select.select([master], [], [], 0.2)[0]:
                    output.extend(os.read(master, 65536))
            os.write(master, b"q")
            equal(child.wait(timeout=10), 0, "q exits live watch")
            while select.select([master], [], [], 0.1)[0]:
                output.extend(os.read(master, 65536))
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
        for marker in (b"\x1b[?1049h", b"\x1b[?25l", b"ISG telemetry", b"\x1b[?1049l", b"\x1b[?25h"):
            assert marker in output, "missing terminal marker " + repr(marker)
        equal(termios.tcgetattr(slave), original, "original termios restored")
    finally:
        os.close(slave)
        os.close(master)


def command_line(fixture, peer, device):
    for shell in ("bash", "zsh", "fish"):
        script = peer.text("completions", shell)
        equal(peer.json("completions", shell).strip(), script, shell + " completion JSON")
        tokens = [
            "isgctl", "sim-scenario", "pin-imbalance", "watchdog-timeout",
            "amd-tuning", "inventory", "watchdog-status", "overdrive_clamp",
        ]
        if shell == "fish":
            tokens.extend(["-l amd-scenario", "-l format", "-l stress-timeout-ms"])
        else:
            tokens.extend(["--amd-scenario", "--format", "--stress-timeout-ms"])
        for item in tokens:
            assert item in script, (shell, item)
        if shell == "bash":
            subprocess.run(["bash", "-n"], input=script.encode(), check=True)
    watch_frames(peer, device)
    watch_frames(peer, device, ("--live",))
    live_terminal(fixture)
    passed("completion-scripts-json-watch-and-live-pty")
    if "ISG_PREVIOUS_CTL" in os.environ:
        old = Peer(fixture, [], os.environ["ISG_PREVIOUS_CTL"])
        equal(card(old.json("probe-caps", "--device", A))["identity"], device, "old capability schema")
        equal(card(old.json("status", "--device", A))["identity"], device, "old status schema")
        watch_frames(old, device)
        passed("previous-release-client", version=old.text("--version"))


def curves(fixture, peer):
    raw = fixture.base / "template.json"
    imported = fixture.base / "import.json"
    edited = fixture.base / "edit.json"
    exported = fixture.base / "export.json"
    writes = fixture.observe()["writes"]
    peer.json("vf", "export", "--template", "--output", raw)
    peer.json("vf", "import", "--input", raw, "--output", imported)
    original = peer.json("vf", "import", "--input", imported)
    points = original["points"]
    equal(len(points), 256, "template length")
    first, active, last = 42, 64, 105
    delta = 120
    edit = dict(op="drag", index=active, mode="relative", bounds_mhz=[0, 5000],
                target_mhz=points[active]["base_mhz"] + delta,
                selection_mv=[points[first]["mv"], points[last]["mv"]])
    peer.json("vf", "edit", "--curve", imported, "--edit", json.dumps(edit), "--output", edited)
    peer.json("vf", "export", "--curve", edited, "--output", exported)
    draft = peer.json("vf", "import", "--input", exported)
    target = []
    equal(len(draft["points"]), len(points), "edited curve length")
    for i, (base, changed) in enumerate(zip(points, draft["points"])):
        offset = base["offset_mhz"] + (delta if first <= i <= last else 0)
        equal(changed, dict(base, offset_mhz=offset), "relative drag row " + str(i))
        target.append(changed["base_mhz"] + offset)
    preview = peer.json("vf", "preview", "--device", A, "--curve", exported)
    plan = preview["plan"]
    equal((preview["device"], preview["target_mhz"], preview["voltage_mv"]),
          (A, target, [p["mv"] for p in points]), "preview binding and axes")
    equal((plan["point_count"], len(plan["predicted_mhz"])), (256, 256), "predicted points")
    errors = [p - t for p, t in zip(plan["predicted_mhz"], target)]
    equal(plan["error_mhz"], errors, "pointwise prediction error")
    equal(plan["max_abs_error_mhz"], max(abs(v) for v in errors), "maximum error")
    assert math.isclose(plan["rms_error_mhz"], math.sqrt(sum(e*e for e in errors) / len(errors)))
    assert plan["rms_error_mhz"] > 0
    equal(fixture.observe()["writes"], writes, "preview was read-only")
    passed("relative-vf-selection-and-daemon-prediction", group_points=last-first+1,
           predicted_points=len(errors), rms_error_mhz=plan["rms_error_mhz"])


def scenario(peer, name, steps):
    result = peer.json("sim-scenario", "--device", A, name)
    equal((result["device"], result["scenario"], result["applied_steps"]), (A, name, steps), name)


def fans(fixture, admin, monitor):
    path = fixture.base / "fan.json"
    admin.json("fan", "edit", "--node", "0=0", "--node", "100=100", "--hysteresis-c",
               "4", "--interval-ms", "250", "--mode", "linear", "--output", path)
    temps = [40, 60, 74, 72, 70, 69, 56, 40]
    samples = monitor.json("fan", "preview", "--policy", path, "--temp-c",
                           ",".join(str(t) for t in temps))["samples"]
    equal([s["cached_percent"] for s in samples], [40, 60, 74, 74, 74, 69, 56, 40], "cooling latch")
    equal([s["request"] for s in samples[3:5]], [None, None], "held fan issues no update")
    before = len(fixture.observe()["writes"])
    scenario(admin, "thermal-cycle", 16)
    observed = fixture.observe()
    writes = [w["readback"]["percent"] for w in observed["writes"][before:]
              if w["bdf"] == A and w["operation"] == "set_fan" and w["accepted"]]
    expected = [40, 60, 74, 69, 56, 40]
    equal(writes[-len(expected):], expected, "observed equipment writes after hysteresis")
    equal(card(observed)["fans"][0]["percent"], 40, "final equipment fan")
    passed("fan-preview-and-daemon-hysteresis", equipment_writes=writes)


def transactions(fixture, admin, monitor):
    initial = card(fixture.observe())["power_limit_mw"]
    confirm_tx = "desktop-confirm"
    tx = "desktop-expiry"
    def apply(name, mw):
        receipt = admin.json("apply", "--device", A, "--transaction", name,
                             "--timeout-s", "1", "--power-mw", str(mw))
        equal((receipt["outcome"], receipt["pending_confirmation"]), ("applied", True), "pending trial")
    def advance(ms):
        admin.json("sim-inject", "--device", A, "--fault", json.dumps(dict(kind="advance", ms=ms)))
    def state(name, remaining):
        status = watchdog(fixture)
        equal((status["transaction"], status["remaining_ms"]), (name, remaining), "watchdog status")
        equal(card(monitor.json("status", "--device", A))["pending_transaction"], name, "legacy status")
    apply(confirm_tx, 220000)
    state(confirm_tx, 1000)
    denied = monitor.json("confirm", "--device", A, "--transaction", confirm_tx, rc=1)
    equal(denied["error"]["code"], -32003, "monitor cannot confirm")
    confirmed = admin.json("confirm", "--device", A, "--transaction", confirm_tx)
    equal((confirmed["confirmed"], confirmed["transaction"]), (True, confirm_tx), "confirmation")
    advance(1001)
    state(None, None)
    equal(card(fixture.observe())["power_limit_mw"], 220000, "confirmed power after original deadline")
    apply(tx, 210000)
    advance(999)
    state(tx, 1)
    equal(card(fixture.observe())["power_limit_mw"], 210000, "equipment before expiry")
    advance(1)
    state(None, None)
    equal(card(fixture.observe())["power_limit_mw"], 220000, "rollback to confirmed power")
    late = admin.json("confirm", "--device", A, "--transaction", tx, rc=1)
    equal(late["error"]["code"], -32011, "expired trial cannot be confirmed")
    reset = admin.json("reset", "--device", A)
    equal(reset["pending_confirmation"], True, "default settings are a new guarded trial")
    admin.json("confirm", "--device", A, "--transaction", reset["transaction"])
    state(None, None)
    equal(card(fixture.observe())["power_limit_mw"], initial, "default power restored")
    passed("watchdog-confirm-and-deadline-rollback", before_expiry_ms=1, restored_mw=220000)


def protection(fixture, admin, monitor):
    denied = monitor.json("sim-scenario", "--device", A, "pin-imbalance", rc=1)
    equal(denied["error"]["code"], -32003, "monitor cannot inject")
    before = len(fixture.observe()["writes"])
    scenario(admin, "pin-imbalance", 10)
    detail = monitor.json("safeguard", "status", "--detail", "--device", A)
    latest = next(c["latest"] for c in detail["connectors"] if c["connector"] == "c0")
    pins = [5800, 5900, 6000, 8600, 10900, 5900]
    equal((latest["pins_ma"], latest["currents_stale"], latest["firmware_alarm"]), (pins, False, False),
          "six live software-alarm inputs")
    floor = detail["device_min_mw"]
    at75 = detail["default_mw"] * 3 // 4
    equal((at75, floor, detail["protection_ceiling_mw"]), (180000, 200000, max(at75, floor)),
          "board floor limits the 75 percent target")
    observed = fixture.observe()
    equal(card(observed)["power_limit_mw"], floor, "independent protection readback")
    assert any(w["bdf"] == A and w["operation"] == "set_power_limit" and w["readback"]["mw"] == floor
               for w in observed["writes"][before:])
    assert detail["events"] and not detail["acknowledged"]
    denied = monitor.json("safeguard", "ack", "--device", A, rc=1)
    equal(denied["error"]["code"], -32003, "monitor cannot acknowledge")
    ack = admin.json("safeguard", "ack", "--device", A)
    equal((ack["acknowledged"], ack["protection_ceiling_mw"]), (True, floor), "ack retains protection")
    passed("six-pin-imbalance-and-75-percent-floor", pins_ma=pins, nominal_mw=at75, enforced_mw=floor)


def x11(fixture, prefix):
    return prefix + ["env", "-u", "WAYLAND_DISPLAY", "LIBGL_ALWAYS_SOFTWARE=1",
                     "GALLIUM_DRIVER=llvmpipe", "WINIT_X11_SCALE_FACTOR=1",
                     "XDG_RUNTIME_DIR=" + str(fixture.base), "HOME=" + str(fixture.base),
                     "xvfb-run", "-a", "-s", "-screen 0 1280x900x24 -nolisten tcp"]


def native_controls(fixture, admin, prefix):
    initial = card(fixture.observe())["power_limit_mw"]
    tx = "native-confirm"
    admin.json("apply", "--device", A, "--transaction", tx, "--timeout-s", "30", "--power-mw", "225000")
    helper = Path(__file__).with_name("native_input.py")
    binary = str(Path(os.environ["ISG_BINDIR"]) / "isg-gui")
    action = json.loads(command(x11(fixture, prefix) + [sys.executable, "-B", helper, binary,
                                fixture.bin["isgctl"], fixture.socket, tx], timeout=180))
    equal(action["confirmed"], tx, "native confirmation")
    trial = watchdog(fixture)
    equal(trial["transaction"], action["reset_trial"], "native reset started a guarded trial")
    equal(card(fixture.observe())["power_limit_mw"], initial, "equipment readback after native reset")
    admin.json("sim-inject", "--device", A, "--fault",
               json.dumps(dict(kind="advance", ms=trial["remaining_ms"])))
    equal(watchdog(fixture)["transaction"], None, "unconfirmed native reset expired")
    equal(card(fixture.observe())["power_limit_mw"], 225000, "restored power from native confirmation")
    passed("native-confirm-and-reset-shortcut", confirmed_mw=225000, rollback_mw=225000)


def windows(fixture, admin_prefix, monitor_prefix, admin_id, monitor_id, device):
    binary = str(Path(os.environ["ISG_BINDIR"]) / "isg-gui")
    root = subprocess.run(["sudo", "-n", binary, "--help"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    equal(root.returncode, 1, "UID 0 refusal exit")
    assert b"refuses root" in root.stderr and not root.stdout
    passed("gui-refuses-real-uid-zero")
    writes = fixture.observe()["writes"]
    for prefix, identity, readonly in [(monitor_prefix, monitor_id, False), (admin_prefix, admin_id, False),
                                        (admin_prefix, admin_id, True)]:
        opts = ["--readonly"] if readonly else []
        args = x11(fixture, prefix) + [
                         binary, "--socket", fixture.socket, "--theme", "dark", "--smoke-frames", "48"] + opts
        report = json.loads(command(args, timeout=240))
        equal((report["event"], report["frames"], report["backend"], report["connected"]),
              ("isg-gui-smoke", 48, "Glow", True), "real framebuffer and daemon")
        equal((report["identity"], report["device"], report["uuid"]), (identity, A, device["uuid"]),
              "native GUI identity matches CLI and simulator")
        equal((report["readonly"], report["can_write"]), (readonly, identity["can_write"] and not readonly),
              "desktop session permission")
        assert "llvmpipe" in report["renderer"].lower(), report
        equal(report["pixels"], [1200, 800], "native framebuffer dimensions")
        passed("native-x11-window", **report)
    equal(fixture.observe()["writes"], writes, "rendering left device settings unchanged")


def offline_v2_replay(admin_prefix, monitor_prefix):
    binary = str(Path(os.environ["ISG_BINDIR"]) / "isg-gui")
    with rig() as fixture:
        admin = Peer(fixture, admin_prefix)
        rec = admin.json("record", "start", "--format", "v2",
                         "--max-duration-secs", "120", "--max-bytes", "4194304")
        equal((rec["active"], rec["version"]), (True, 2), "v2 recording started for GUI replay")
        admin.json("sim-inject", "--device", A, "--fault", json.dumps(dict(kind="advance", ms=10)))
        job = admin.json("--sim", "stress", "start", "--device", A, "--workload", "vram",
                         "--expected-min-work", "4097", "--timeout-ms", "30000", "--seed", "17")

        def finished():
            current = admin.json("--sim", "stress", "status", "--device", A,
                                 "--run-id", str(job["run_id"]))
            return current if current["termination_reason"] is not None else None

        done = until(finished, "simulated vram stress for v2 replay", timeout=45, live=fixture.daemon)
        equal((done["termination_reason"], done["passed"], done["data_errors"]),
              ("completed", True, 0), "recorded vram stress result")
        capture = fixture.base / "gui-v2-replay.jsonl"
        receipt = admin.json("record", "stop", "--output", str(capture))
        equal((receipt["active"], receipt["version"]), (False, 2), "v2 recording stopped")
        lines = [json.loads(line) for line in capture.read_text(encoding="utf-8").splitlines()]
        assert lines and all(entry["version"] == 2 for entry in lines), "expected v2 JSONL lines"
        kinds = {entry["kind"] for entry in lines}
        assert "gpu_observations" in kinds and "stress_status" in kinds, kinds

        stop(fixture.daemon)
        stop(fixture.sim)
        equal(fixture.daemon.returncode, 0, "daemon clean shutdown before offline GUI replay")

        absent = str(fixture.base / "offline-absent.sock")
        args = x11(fixture, monitor_prefix) + [
            binary, "--replay", str(capture), "--socket", absent,
            "--theme", "dark", "--smoke-frames", "24",
        ]
        report = json.loads(command(args, timeout=240))
        equal((report["event"], report["frames"], report["backend"], report["connected"]),
              ("isg-gui-smoke", 24, "Glow", False), "offline v2 replay smoke")
        equal((report["readonly"], report["can_write"]), (True, False),
              "offline v2 replay permissions")
        equal((report["replay_version"], report["replay_error"]), (2, ""),
              "offline v2 replay version and zero error")
        equal(report["identity"], None, "offline v2 replay has no daemon identity")
        assert "llvmpipe" in report["renderer"].lower(), report
        equal(report["pixels"], [1200, 800], "offline v2 replay framebuffer dimensions")
        passed("offline-v2-replay-x11-window", **report)


def main():
    if not Path(os.environ["ISG_BINDIR"], "isg-gui").is_file():
        raise SystemExit("RELEASE_DIRECTORY must contain isg-gui, isgctl, isgd and isg-sim")
    with credentials() as (admin_prefix, monitor_prefix):
        with rig() as fixture:
            admin = Peer(fixture, admin_prefix)
            monitor = Peer(fixture, monitor_prefix)
            admin_id, monitor_id = admin.json("whoami"), monitor.json("whoami")
            for identity, role in ((admin_id, "administrator"), (monitor_id, "monitor")):
                equal(identity, dict(effective_role=role, sim_mode=True, can_write=role == "administrator"),
                      "daemon peer credentials")
            device = card(fixture.observe())["identity"]
            equal(card(monitor.json("probe-caps"))["identity"], device, "independent device identity")
            passed("ordinary-peer-credentials", admin=admin_id, monitor=monitor_id)
            command_line(fixture, monitor, device)
            curves(fixture, monitor)
            windows(fixture, admin_prefix, monitor_prefix, admin_id, monitor_id, device)
        # Each scenario starts with the documented default board, clock and ownership.
        for case in (transactions, fans, protection):
            with rig() as fixture:
                case(fixture, Peer(fixture, admin_prefix), Peer(fixture, monitor_prefix))
        with rig() as fixture:
            native_controls(fixture, Peer(fixture, admin_prefix), admin_prefix)
        offline_v2_replay(admin_prefix, monitor_prefix)


if __name__ == "__main__":
    main()
