import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
from xml.sax.saxutils import escape

import dbus

from private_logind import CONTROL, NAME, PATH
from device_cases import sample
from support import A, HERE, Rig, card, command, equal, scenarios, stop, suite, until


def manager(*args):
    return command(["systemctl"] + list(args), timeout=120)


def unit_command(argv):
    # Each argument is one systemd word, including paths supplied by ISG_BINDIR.
    return " ".join('"' + str(arg).replace("\\", "\\\\").replace('"', '\\"')
                    .replace("%", "%%").replace("$", "$$") + '"' for arg in argv)


class SystemRig(Rig):
    def __init__(self, base):
        super().__init__(base, 570)
        self.units = {}
        self.started = []
        self.address = "unix:path=" + str(base / "bus")
        self.env["DBUS_SYSTEM_BUS_ADDRESS"] = self.address
        self.broker = self.login = self.bus = None

    def init_bus(self):
        config = self.base / "bus.conf"
        config.write_text("""<busconfig><type>system</type><listen>{}</listen>
<auth>EXTERNAL</auth><policy user="root"><allow own="org.freedesktop.login1"/>
<allow send_destination="*"/><allow send_type="signal"/><allow receive_sender="*"/>
</policy></busconfig>""".format(escape(self.address)), encoding="utf-8")
        self.broker = self.launch(["dbus-daemon", "--nofork", "--config-file=" + str(config)])
        until(lambda: (self.base / "bus").is_socket(), "private system bus", live=self.broker)
        self.bus = dbus.bus.BusConnection(self.address)
        self.login = self.launch([sys.executable, "-B", str(HERE / "private_logind.py"), self.address])
        until(lambda: self.bus.name_has_owner(NAME), "private login1 name", live=self.login)
        owner = str(self.bus.get_name_owner(NAME))
        driver = dbus.Interface(self.bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus"),
                                "org.freedesktop.DBus")
        equal(int(driver.GetConnectionUnixProcessID(owner)), self.login.pid, "owner of the login1 name")
        self.controls = dbus.Interface(self.bus.get_object(NAME, PATH), CONTROL)

    def install_unit(self, name, body):
        unit = self.base.name + "-" + name + ".service"
        path = Path("/run/systemd/system") / unit
        with path.open("x", encoding="utf-8") as out:
            out.write("[Unit]\nDescription=ISG isolated acceptance {}\n[Service]\n".format(name))
            if Path("/sys/fs/selinux/enforce").is_file():
                # This unit hosts a private test bus and arbitrary tmp paths. The
                # installed-unit gate executes the actual confined service separately.
                out.write("SELinuxContext=system_u:system_r:unconfined_service_t:s0\n")
            out.write(body)
        self.units[name] = unit
        return unit

    def launch_units(self):
        launcher = ["/usr/bin/env"] if Path("/sys/fs/selinux/enforce").is_file() else []
        self.install_unit("sim", "ExecStart=" + unit_command(launcher + self.sim_args) + "\n")
        helper = self.base / "stop_post.py"
        shutil.copyfile(str(HERE / helper.name), str(helper))
        recovery = [sys.executable, "-B", helper, self.base] + self.daemon_args + ["--recover-fans"]
        self.install_unit("control", "Environment=DBUS_SYSTEM_BUS_ADDRESS={}\n".format(self.address) +
                          "ExecStart=" + unit_command(launcher + self.daemon_args) + "\nExecStopPost=" +
                          unit_command(recovery) + "\nRestart=no\nTimeoutStopSec=110\n")
        manager("daemon-reload")
        for name, target in [("sim", self.sim_socket), ("control", self.socket)]:
            self.started.append(self.units[name])
            manager("start", self.units[name])
            until(lambda: Path(target).is_socket(), name + " unit socket")
            manager("is-active", "--quiet", self.units[name])
        self.ctl("probe-caps")
        self.main_pid = int(self.prop("MainPID"))
        self.sim_pid = int(manager("show", self.units["sim"], "-p", "MainPID", "--value"))
        if min(self.main_pid, self.sim_pid) <= 1 or self.main_pid == self.sim_pid:
            raise AssertionError("expected independent system units with distinct running PIDs")

    def prop(self, name):
        return manager("show", self.units["control"], "-p", name, "--value")

    def close(self):
        self.release_post()
        errors = []
        try:
            for unit in reversed(self.started):
                try:
                    manager("stop", unit)
                except (AssertionError, subprocess.TimeoutExpired) as error:
                    errors.append(str(error))
            for unit in self.units.values():
                # A killed service remains in systemd's failed-unit table.
                try:
                    if manager("show", unit, "-p", "ActiveState", "--value") == "failed":
                        manager("reset-failed", unit)
                except (AssertionError, subprocess.TimeoutExpired) as error:
                    errors.append(str(error))
        finally:
            try:
                for unit in self.units.values():
                    (Path("/run/systemd/system") / unit).unlink()
                if self.units:
                    manager("daemon-reload")
            finally:
                if self.bus:
                    self.bus.close()
                stop(self.login)
                stop(self.broker)
                self.log.close()
        if errors:
            raise RuntimeError("\n".join(errors))

    def release_post(self):
        hold = self.base / "hold-post"
        if hold.exists():
            hold.unlink()

    def holds(self):
        return tuple(map(int, self.controls.Inhibitors()))


@contextlib.contextmanager
def system_rig():
    if os.geteuid() or Path("/proc/1/comm").read_text(encoding="ascii").strip() != "systemd":
        raise RuntimeError("run as root on Linux with systemd as PID 1")
    with tempfile.TemporaryDirectory(prefix="isg-unit-e2e-", dir="/run") as root:
        s = SystemRig(Path(root))
        try:
            s.init_bus()
            s.launch_units()
            yield s
        except BaseException:
            if s.started:
                print(command(["journalctl", "-b", "-n", "40", "--no-pager", "-u", s.started[-1]]),
                      file=sys.stderr)
            s.log.flush()
            s.log.seek(0)
            print(s.log.read()[-4000:], file=sys.stderr)
            raise
        finally:
            s.close()


def kill_unit():
    case = scenarios()["sim-stop-post"]
    with system_rig() as s:
        events = case["input"]["events"]
        candidate = events[0]
        tx = case["input"]["tx_id"]
        report = s.apply(tx, "--timeout-s", str(candidate["deadline_ms"] // 1000), "--power-mw",
                         str(candidate["power_mw"]), "--fan", "0={}".format(candidate["fan0_pct"]))
        equal(report["outcome"], "applied", "guard trial")
        s.program({"event": "at", "at_ms": events[1]["at_ms"]})
        (s.base / "hold-post").touch()
        manager("kill", "--kill-who=main", "--signal=SIGKILL", s.units["control"])
        marker = s.base / "post-entered"
        until(marker.is_file, "PID 1 executing ExecStopPost")
        receipt = json.loads(marker.read_text(encoding="utf-8"))
        equal([receipt["result"], receipt["exit_code"], receipt["exit_status"]],
              ["signal", "killed", "KILL"], "systemd main process status")
        equal(Path("/proc/{}".format(s.main_pid)).exists(), False, "dead controller before recovery")
        equal(int(s.prop("ControlPID")), receipt["pid"], "systemd's running stop-post process")
        before = s.observe()
        rows = [[before["now_ns"] // 1000000, card(before)["fans"][0]["mode"], card(before)["power_limit_mw"]]]
        equal([(w["pid"], w["tx_id"], w["accepted"]) for w in before["writes"]],
              [(s.main_pid, tx, True)] * 2, "only candidate writes before releasing recovery")
        s.program({"event": "at", "at_ms": events[3]["at_ms"]})
        s.release_post()
        until(lambda: s.prop("ActiveState") == "failed", "completed unit and ExecStopPost")
        equal(s.prop("Result"), "signal", "unit failure cause")
        first = s.observe()
        extra = first["writes"][len(before["writes"]):]
        equal([(w["pid"], w["role"], w["readback_status"], w["readback"] == w["setting"]) for w in extra],
              [(receipt["pid"], "recover-fans", "ok", True)] * 2, "stop-post writes and exact readbacks")
        s.program({"event": "at", "at_ms": events[4]["at_ms"]})
        s.recover()
        final = s.observe()
        equal(final["writes"], first["writes"], "second independent cleanup")
        rows.append([final["now_ns"] // 1000000, card(final)["fans"][0]["mode"], card(final)["power_limit_mw"]])
        actual = dict(rows=rows, stop_post_fan_auto_writes=sum(w["symbol"] == "nvmlDeviceSetDefaultFanSpeed_v2" for w in extra),
                      stop_post_power_writes=sum(w["operation"] == "set_power_limit" for w in extra),
                      candidate_replays=sum(w["tx_id"] == tx for w in extra),
                      old_session_writes_accepted_after_kill=sum(w["pid"] == s.main_pid and w["accepted"] for w in extra))
        equal(actual, case["expected"], "all Chapter 14 sim-stop-post fields")


def sleep_unit():
    with system_rig() as s:
        until(lambda: s.holds() == (1, 1), "daemon's first delay inhibitor")
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[6000] * 6, alarm=False))
        s.inject("advance", ms=0)
        original = s.status()
        old_epoch = original["telemetry"]["bus_epoch"]
        equipment = s.observe()
        old_boot = equipment["boot_id"]
        old_psu = equipment["psu"]["epoch"]
        old_gpu = card(original)["identity"]["generation"]
        s.apply("sleep-trial", "--power-mw", "200000", "--fan", "0=63")
        s.controls.SetPreparing(True)
        until(lambda: s.status()["sleeping"], "authenticated PrepareForSleep(true)")
        until(lambda: s.holds() == (1, 0), "release of the actual inhibitor FD")
        before = s.observe()
        equal([card(before)["fans"][0]["mode"], card(before)["power_limit_mw"]], ["auto", 240000],
              "sleep rollback")
        s.controls.SetPreparing(True)
        s.program(dict(event="psu_online", online=False))
        s.program({"event": "at", "at_ms": 30000})
        denied = s.apply("asleep-write", "--power-mw", "190000", rc=1)
        equal([denied["source"], denied["error"]["code"]], ["daemon", -32009], "control denied during sleep")
        sleeping = s.status()
        equal([sleeping["sleeping"], sleeping["telemetry"]["bus_epoch"]], [True, old_epoch], "duplicate sleep")
        time.sleep(0.35)
        equal(s.observe()["operations"], before["operations"], "no hardware reads or writes during sleep")
        s.controls.SetPreparing(False)
        until(lambda: s.holds() == (2, 1), "reacquired inhibitor after wake and rebind")
        awake = s.status()
        new_epoch = awake["telemetry"]["bus_epoch"]
        equal([awake["sleeping"], new_epoch != old_epoch], [False, True], "paired wake and epoch change")
        gpu = sample(awake["telemetry"], "gpu.gpu_temperature", "sim.nvml")
        psu = sample(awake["telemetry"], "c0.pin1.current")
        equal([card(awake)["identity"]["generation"] > old_gpu, gpu["stale"], gpu["sample_seq"],
               psu["value"], psu["sample_seq"], psu["stale"]], [True, False, 1, None, None, True],
              "GPU returns before the PSU; no prior PSU sample leaks across wake")
        s.program(dict(event="psu_online", online=True))
        packet = dict(event="hid_report", serial="SIM-PSU-A", provider_epoch=old_psu, connector="c0",
                      seq=1, collected_at_ms=30000, report=dict(stream="currents", pins_ma=[7100] * 6))
        s.program(packet, rc=1)
        s.inject("advance", ms=0)
        psu = sample(s.status()["telemetry"], "c0.pin1.current")
        equal([psu["value"], psu["sample_seq"], psu["stale"]], [None, None, True], "late PSU report rejected")
        packet["provider_epoch"] = s.observe()["psu"]["epoch"]
        s.program(packet)
        s.inject("advance", ms=0)
        psu = sample(s.status()["telemetry"], "c0.pin1.current")
        equal([psu["value"], psu["sample_seq"], psu["stale"], psu["collected_at_mono_ns"]],
              [7.1, 1, False, 30000000000], "first trusted new PSU sample")
        s.controls.SetPreparing(False)
        time.sleep(0.35)
        equal([s.holds(), s.status()["telemetry"]["bus_epoch"]], [(2, 1), new_epoch], "duplicate wake")
        equal(s.observe()["boot_id"], old_boot, "unchanged boot ID across sleep")
        equal(s.observe()["writes"], before["writes"], "no candidate or power-cap writes during wake")
        denied = s.ctl("confirm", "--device", A, "--transaction", "sleep-trial", rc=1)
        equal([denied["source"], denied["error"]["code"]], ["daemon", -32011], "old confirmation at deadline")
        manager("stop", s.units["control"])
        receipt = json.loads((s.base / "post-entered").read_text(encoding="utf-8"))
        equal([receipt["result"], s.prop("ActiveState"), s.prop("Result")],
              ["success", "inactive", "success"], "normal service stop and successful ExecStopPost")


if __name__ == "__main__":
    sys.exit(suite("systemd", [("sim-stop-post", kill_unit), ("login1-sleep-wake", sleep_unit)]))
