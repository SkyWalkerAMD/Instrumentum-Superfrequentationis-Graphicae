"""Prove a Rocky 8 controller stops its authenticated synthetic provider through PID 1."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import threading
import time


UNIT = "isg-plugin-labpsu.service"
CONTROLLER = "isgd.service"
HELPER = "/usr/libexec/isg/plugins/isgctl"
DAEMON = "/usr/sbin/isgd"
MANAGER = "org.freedesktop.systemd1.Manager"
ZERO_CAPS = ["0000000000000000"]


def require(value, message):
    if not value:
        raise ValueError(message)


def output(*args):
    return subprocess.check_output(args, universal_newlines=True, timeout=20).strip()


def digest(path):
    result = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for chunk in iter(lambda: stream.read(131072), b""):
            result.update(chunk)
    return result.hexdigest()


def write_json(path, value):
    pending = path.with_name(path.name + ".pending")
    with pending.open("w") as stream:
        json.dump(value, stream, indent=2, sort_keys=True)
        stream.write("\n")
    pending.replace(path)


def state(unit):
    fields = output("systemctl", "show", unit, "-p", "MainPID", "-p", "ActiveState", "-p", "InvocationID", "-p", "Result")
    return dict(line.split("=", 1) for line in fields.splitlines())


def process(pid):
    p = Path("/proc") / str(pid)
    fields = {}
    for line in (p / "status").read_text().splitlines():
        key, _, value = line.partition(":")
        if key in ("State", "Uid", "Gid", "CapEff", "CapBnd", "NoNewPrivs", "Seccomp"):
            fields[key] = value.split()
    return dict(pid=pid, start_ticks=int((p / "stat").read_text().rsplit(")", 1)[1].split()[19]),
                exe=os.readlink(str(p / "exe")), context=(p / "attr/current").read_bytes().rstrip(b"\0\n").decode(),
                cgroup=(p / "cgroup").read_text().splitlines(), status=fields,
                argv=[s.decode() for s in (p / "cmdline").read_bytes().split(b"\0") if s])


def snapshot(pid, unit):
    return dict(unit=state(unit), peer=process(pid), time=time.time(), monotonic=time.monotonic())


def match_rule(kind, member, index):
    return "type='%s',interface='%s',member='%s',arg%d='%s'" % (kind, MANAGER, member, index, UNIT)


def monitor_command(rules):
    return ["stdbuf", "-oL", "dbus-monitor", "--system"] + rules


def close_monitor(monitor):
    if monitor.poll() is None:
        monitor.terminate()
        try:
            monitor.wait(timeout=5)
        except subprocess.TimeoutExpired:
            monitor.kill()
            monitor.wait(timeout=5)


def observe(directory):
    import dbus
    bus = dbus.SystemBus(private=True)
    broker = dbus.Interface(bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus"), "org.freedesktop.DBus")
    methods = []
    rules = [match_rule("method_call", member, 0) for member in ("StartUnit", "StopUnit")]
    monitor = subprocess.Popen(monitor_command(rules), stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               universal_newlines=True, bufsize=1)
    done = threading.Event()
    original_parent = os.getppid()

    def stop_observing():
        while not done.wait(.1):
            if (directory / "stop-observer.done").exists() or os.getppid() != original_parent:
                break
        close_monitor(monitor)

    def interrupted(_number, _frame):
        done.set()

    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, interrupted)
    watcher = threading.Thread(target=stop_observing)
    watcher.start()
    try:
        with (directory / "stop-bus-methods.log").open("x", buffering=1) as raw:
            for line in monitor.stdout:
                raw.write(line)
                if "member=NameAcquired" in line:
                    (directory / "stop-observer.ready").touch()
                found = re.search(r"sender=(:\d+\.\d+) -> destination=(:\d+\.\d+) .*member=(StartUnit|StopUnit)\b", line)
                if not found:
                    continue
                sender, target, method = found.groups()
                entry = dict(sender=sender, target=target, method=method, monotonic=time.monotonic())
                try:
                    entry["sender_uid"] = int(broker.GetConnectionUnixUser(sender))
                    entry["target_pid"] = int(broker.GetConnectionUnixProcessID(target))
                    entry["target_uid"] = int(broker.GetConnectionUnixUser(target))
                    entry["sender_process"] = process(int(broker.GetConnectionUnixProcessID(sender)))
                    entry["unit_main_pid"] = int(state(CONTROLLER)["MainPID"])
                except (dbus.DBusException, FileNotFoundError, ProcessLookupError) as error:
                    entry["lookup_error"] = str(error)
                methods.append(entry)
                write_json(directory / "stop-observer-peers.json", dict(methods=methods))
    finally:
        done.set()
        watcher.join(timeout=10)
        bus.close()


def messages(raw):
    sections = []
    for line in raw.splitlines(True):
        if line.startswith(("method call ", "method return ", "signal ", "error ")):
            sections.append([line])
        elif sections:
            sections[-1].append(line)
    return ["".join(lines) for lines in sections]


def stop_job(raw, sender, target):
    sections = messages(raw)
    outgoing = "sender=" + sender + " -> destination=" + target + " "
    incoming = "sender=" + target + " -> destination=" + sender + " "
    calls = [s for s in sections if s.startswith("method call ") and outgoing in s
             and "member=StopUnit" in s and 'string "' + UNIT + '"' in s and 'string "fail"' in s]
    if len(calls) != 1:
        return None
    serial = re.search(r"\bserial=(\d+)\b", calls[0]).group(1)
    replies = [s for s in sections if s.startswith("method return ") and incoming in s
               and re.search(r"\breply_serial=" + serial + r"\b", s)]
    if len(replies) != 1:
        return None
    job = re.search(r'object path "(/org/freedesktop/systemd1/job/(\d+))"', replies[0])
    if not job:
        return None
    removed = [s for s in sections if s.startswith("signal ") and "sender=" + target + " " in s
               and "member=JobRemoved" in s and re.search(r"\buint32 " + job[2] + r"\b", s)
               and 'object path "' + job[1] + '"' in s and 'string "' + UNIT + '"' in s and 'string "done"' in s]
    if not removed:
        return None
    return dict(request=calls[0], reply=replies[0], removed=removed[0], method_serial=int(serial),
                job=int(job[2]), job_path=job[1])


def authenticated(pid, unit, executable, domain, uid, gid):
    result = snapshot(pid, unit)
    identity, running = result["peer"], result["unit"]
    fields = identity["status"]
    require(running["ActiveState"] == "active" and running["MainPID"] == str(pid)
            and re.fullmatch(r"[0-9a-f]{32}", running["InvocationID"]), "unexpected active invocation of " + unit)
    require(identity["exe"] == executable and os.path.samefile("/proc/{}/exe".format(pid), executable)
            and ":" + domain + ":" in identity["context"], "unexpected executable or SELinux domain for " + unit)
    require(fields["Uid"] == [str(uid)] * 4 and fields["Gid"] == [str(gid)] * 4 and
            fields["CapEff"] == fields["CapBnd"] == ZERO_CAPS and fields["NoNewPrivs"] == ["1"]
            and fields["Seccomp"] == ["2"], "unexpected process credentials for " + unit)
    identity["exe_sha256"] = digest("/proc/{}/exe".format(pid))
    require(identity["exe_sha256"] == digest(executable), "installed executable changed during identification")
    return result


def same_provider(before):
    pid = before["peer"]["pid"]
    try:
        current = snapshot(pid, UNIT)
    except (FileNotFoundError, ProcessLookupError):
        return None
    if (current["unit"]["MainPID"] == str(pid) and current["unit"]["InvocationID"] == before["unit"]["InvocationID"]
            and current["peer"]["start_ticks"] == before["peer"]["start_ticks"]):
        return current
    return None


def signal_provider(name):
    output("systemctl", "kill", "--kill-who=main", "--signal=" + name, UNIT)


def edge(tag, directory, phase):
    script = Path(__file__).resolve().parents[1] / "scripts" / "test-package-audit.py"
    subprocess.check_call([sys.executable, "-B", str(script), "--runtime-marker", tag, str(directory), phase], timeout=120)


def exercise(tag, directory, controller, provider, unit):
    import pwd
    require(unit == UNIT and controller > 1 and provider > 1 and controller != provider
            and re.fullmatch(r"isg-package-[0-9]+-[0-9]+", tag), "unexpected managed provider or audit tag")
    sample = json.loads((directory / "runtime-sample.json").read_text())
    require(sample["controller_pid"] == controller and sample["provider_pid"] == provider
            and sample["after"]["whoami"]["sim_mode"] and sample["after"]["plugin"]["source_count"] == 16
            and sample["after"]["plugin"]["online"], "expected the live installed simulator and its 16 sources")
    peers = json.loads((directory / "stop-observer-peers.json").read_text())
    starts = [m for m in peers["methods"] if m["method"] == "StartUnit" and m.get("sender_uid") == 0
              and m.get("target_pid") == 1 and m.get("target_uid") == 0 and m.get("unit_main_pid") == controller
              and m.get("sender_process", {}).get("pid") == controller]
    require(len(starts) == 1, "missing unique authenticated native StartUnit from this controller")
    sender, target = starts[0]["sender"], starts[0]["target"]
    account = pwd.getpwnam("isg-labpsu")
    control = authenticated(controller, CONTROLLER, DAEMON, "isgd_t", 0, 0)
    before = authenticated(provider, UNIT, HELPER, "isg_plugin_t", account.pw_uid, account.pw_gid)
    require(starts[0]["sender_process"]["start_ticks"] == control["peer"]["start_ticks"], "controller PID was reused")
    require(before["peer"]["argv"] == [HELPER, "--socket", "/run/isg/plugin-labpsu/provider.sock", "plugin",
            "serve", "--provider", "labpsu", "--device", "lab-psu", "--replay", "/etc/isg/plugin-input/labpsu/normal.jsonl"],
            "the provider command line did not select the packaged synthetic replay fixture")
    cli = ["/usr/bin/isgctl", "--socket", "/run/isg/isgd.sock", "--json"]
    who = json.loads(output(*(cli + ["whoami"])))
    health = json.loads(output(*(cli + ["plugin", "status", "--provider", "labpsu"])))
    require(who.get("sim_mode") is True and health.get("online") is True and health.get("protocol_version") == 2
            and health.get("source_count") == 16, "synthetic v2 provider is no longer serving 16 sources")
    payload = dict(line.split("\t", 1) for line in output("rpm", "-q", "--qf", "[%{FILENAMES}\\t%{FILEDIGESTS}\\n]", "isg").splitlines()
                   if "\t" in line)
    for installed in (control, before):
        identity = installed["peer"]
        require(identity["exe_sha256"] == payload.get(identity["exe"]), "live ELF differs from the installed RPM payload")
    result = dict(sender=sender, target=target, controller=control, provider=before, start_method=starts[0], live_health=health,
                  core_rpm=output("rpm", "-q", "isg"), rpm_payload_sha256={p:payload[p] for p in (DAEMON, HELPER)},
                  boot_id=Path("/proc/sys/kernel/random/boot_id").read_text().strip(), passed=False)
    rules = [match_rule("method_call", "StopUnit", 0) + ",sender='" + sender + "'",
             "type='method_return',destination='" + sender + "'", "type='error',destination='" + sender + "'",
             match_rule("signal", "JobRemoved", 2)]
    observed = directory / "stop-job-bus.log"
    marker = False
    monitor = None
    try:
        with observed.open("x") as stream:
            monitor = subprocess.Popen(monitor_command(rules), stdout=stream, stderr=subprocess.STDOUT)
            until = time.monotonic() + 10
            while time.monotonic() < until and "member=NameAcquired" not in observed.read_text():
                time.sleep(.05)
            require(monitor.poll() is None and "member=NameAcquired" in observed.read_text(), "reply monitor not ready")
            edge(tag, directory, "held-begin")
            marker = True
            require(same_provider(before) is not None, "synthetic provider invocation changed before suspension")
            signal_provider("STOP")
            paused = same_provider(before)
            require(paused and paused["peer"]["status"]["State"][0] == "T", "original provider did not suspend")
            result["paused"] = paused
            require(state(CONTROLLER)["MainPID"] == str(controller), "controller changed before stopping")
            result["controller_stop_requested_at"] = time.time()
            output("systemctl", "--no-block", "stop", CONTROLLER)
            until = time.monotonic() + 35
            while time.monotonic() < until:
                job = stop_job(observed.read_text(), sender, target)
                if job and not (Path("/proc") / str(provider)).exists():
                    stopped = state(UNIT)
                    if stopped["MainPID"] == "0" and stopped["ActiveState"] == "inactive":
                        result.update(job=job, final_unit=stopped, finished_at=time.time(), passed=True)
                        break
                time.sleep(.1)
            require(result["passed"], "controller StopUnit, returned job, JobRemoved(done) and provider exit did not match")
    except BaseException as error:
        result.update(passed=False, error=str(error))
        raise
    finally:
        try:
            if marker:
                current = same_provider(before)
                if current and current["peer"]["status"]["State"][0] == "T":
                    result["restored_original_provider_at"] = time.time()
                    signal_provider("CONT")
                edge(tag, directory, "held-end")
        finally:
            if monitor is not None:
                close_monitor(monitor)
            write_json(directory / "stop-job.json", result)
            (directory / "stop-observer.done").touch()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command")
    watcher = commands.add_parser("observe")
    watcher.add_argument("directory", type=Path)
    check = commands.add_parser("exercise")
    check.add_argument("tag")
    check.add_argument("directory", type=Path)
    check.add_argument("controller", type=int)
    check.add_argument("provider", type=int)
    check.add_argument("unit")
    args = parser.parse_args()
    require(args.command in ("observe", "exercise"), "expected observe or exercise")
    directory = args.directory
    require(os.geteuid() == 0 and directory.resolve() == directory and directory.is_dir()
            and directory.stat().st_uid == 0 and stat.S_IMODE(directory.stat().st_mode) == 0o700,
            "expected the private root-owned package audit directory")
    if args.command == "observe":
        observe(directory)
    else:
        def interrupted(number, _frame):
            raise InterruptedError("test interrupted by signal " + str(number))
        for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
            signal.signal(sig, interrupted)
        exercise(args.tag, directory, args.controller, args.provider, args.unit)


if __name__ == "__main__":
    main()
