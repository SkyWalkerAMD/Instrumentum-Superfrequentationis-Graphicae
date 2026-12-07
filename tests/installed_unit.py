"""Package gate for already-running stock units with the packaged simulator drop-in."""
import json
import os
from pathlib import Path
import sys

from support import A, binaries, card, command, equal, suite, until, value


def installed_unit():
    if os.geteuid() or Path("/proc/1/comm").read_text(encoding="ascii").strip() != "systemd":
        raise RuntimeError("the installed-unit gate needs root and systemd PID 1")
    paths = binaries()
    def prop(unit, key):
        return command(["systemctl", "show", unit + ".service", "-p", key, "--value"])
    def cli(*args):
        return json.loads(command([paths["isgctl"], "--socket", "/run/isg/isgd.sock", "--json"] + list(args)))
    def observe():
        return json.loads(command([paths["isg-sim"], "inspect", "--socket", "/run/isg-sim/device.sock"]))

    attrs = {}
    for unit in ("isgd", "isg-sim"):
        equal(prop(unit, "ActiveState"), "active", "already running packaged " + unit)
        pid = int(prop(unit, "MainPID"))
        attrs[unit] = pid
        if pid <= 1:
            raise RuntimeError("missing packaged " + unit + " main PID")
        exe = os.path.realpath("/proc/{}/exe".format(pid))
        equal(exe, os.path.realpath(paths[unit]), "installed binary of " + unit)
        enforcing = Path("/sys/fs/selinux/enforce")
        if enforcing.is_file() and enforcing.read_text(encoding="ascii").strip() == "1":
            context = Path("/proc/{}/attr/current".format(pid)).read_bytes().strip(b"\0\n").decode()
            equal(context.split(":")[2], {"isgd": "isgd_t", "isg-sim": "isg_sim_t"}[unit],
                  "installed SELinux service domain")
    cmdline = Path("/proc/{}/cmdline".format(attrs["isgd"])).read_bytes().split(b"\0")
    if b"--sim" not in cmdline or b"/run/isg-sim/device.sock" not in cmdline:
        raise RuntimeError("installed controller must run with the packaged simulator drop-in")
    if "--recover-fans" not in prop("isgd", "ExecStopPost"):
        raise RuntimeError("missing installed unit's independent cleanup entry")
    equal(prop("isgd", "Restart"), "on-failure", "stock restart policy")
    caps = cli("probe-caps")
    equal(caps["mode"], "sim", "confirmed simulator backend before control")
    before = observe()
    equal([card(before)["power_limit_mw"], card(before)["fans"][0]["mode"]], [240000, "auto"],
          "disposable package fixture baseline")
    tx = "installed-kill-{}".format(os.getpid())
    report = cli("apply", "--device", A, "--transaction", tx, "--fan", "0=63", "--power-mw", "200000")
    equal([report["outcome"], report["pending_confirmation"]], ["applied", True], "confirmed candidate readback")
    active = observe()
    equal([card(active)["power_limit_mw"], card(active)["fans"][0]["percent"]], [200000, 63],
          "independent pre-kill device observation")
    equal([(w["pid"], w["tx_id"]) for w in active["writes"][len(before["writes"]):]],
          [(attrs["isgd"], tx)] * 2, "candidate from installed controller PID")
    command(["systemctl", "kill", "--kill-who=main", "--signal=SIGKILL", "isgd.service"])

    def new_main():
        current = int(prop("isgd", "MainPID"))
        return current if current > 1 and current != attrs["isgd"] and prop("isgd", "ActiveState") == "active" else None
    restarted = until(new_main, "automatic restart after installed ExecStopPost", timeout=60)
    # A Type=simple unit can be active before the daemon starts accepting RPC.
    def ready():
        try:
            return cli("status", "--device", A)
        except AssertionError:
            return None
    status = until(ready, "restarted installed controller")
    equal([card(status)["pending_transaction"], value(card(status)["settings"], "power_limit")["mw"]],
          [None, 240000], "restarted installed controller's readback")
    final = observe()
    equal([card(final)["power_limit_mw"], card(final)["fans"][0]["mode"]], [240000, "auto"],
          "installed ExecStopPost device readback")
    writes = final["writes"][len(active["writes"]):]
    equal(sorted((w["symbol"], w["role"], w["accepted"], w["readback_status"],
                  w["readback"] == w["setting"]) for w in writes),
          [(op, "recover-fans", True, "ok", True) for op in
           ("nvmlDeviceSetDefaultFanSpeed_v2", "nvmlDeviceSetPowerManagementLimit")],
          "exactly two independently attributed stop-post writes, no candidate replay")
    pids = {w["pid"] for w in writes}
    equal([len(pids), pids.isdisjoint({attrs["isgd"], restarted}), int(prop("isg-sim", "MainPID"))],
          [1, True, attrs["isg-sim"]], "separate cleanup PID and surviving device supervisor")
    print(json.dumps(dict(suite="installed-unit", controller_pid=attrs["isgd"], stop_post_pid=pids.pop(),
                          restarted_pid=restarted, simulator_pid=attrs["isg-sim"])), flush=True)


if __name__ == "__main__":
    sys.exit(suite("installed-unit", [("packaged-sigkill-stop-post", installed_unit)]))
