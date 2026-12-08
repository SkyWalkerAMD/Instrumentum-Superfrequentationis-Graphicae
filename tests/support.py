"""Linux process fixtures. Keep the installed-binary gate usable with Python 3.6."""
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import traceback


A = "0000:21:00.0"
B = "0000:42:00.0"
HERE = Path(__file__).resolve().parent


def binaries():
    result = {}
    for name in ("isg-sim", "isgd", "isgctl"):
        if "ISG_BINDIR" in os.environ:
            path = Path(os.environ["ISG_BINDIR"]).absolute() / name
        else:
            path = HERE.parent / "target" / "release" / name
            if not path.is_file():
                path = Path(shutil.which(name) or "/usr/sbin/" + name)
        if not path.is_file() or not os.access(str(path), os.X_OK):
            raise RuntimeError("Set ISG_BINDIR to the directory containing executable " + name)
        result[name] = str(path)
    return result


def equal(actual, expected, label):
    if actual != expected:
        raise AssertionError("{}: expected {!r}, got {!r}".format(label, expected, actual))


def command(argv, rc=0, env=None, timeout=30):
    p = subprocess.run([str(v) for v in argv], env=env, stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE, encoding="utf-8", timeout=timeout)
    if p.returncode != rc:
        raise AssertionError("{} returned {}, expected {}\n{}\n{}".format(
            argv, p.returncode, rc, p.stdout[-4000:], p.stderr[-4000:]))
    return p.stdout.strip()


def until(check, description, timeout=30, live=None):
    deadline = time.monotonic() + timeout
    while True:
        if live and live.poll() is not None:
            raise RuntimeError("{} exited {} waiting for {}".format(live.args, live.returncode, description))
        value = check()
        if value:
            return value
        if time.monotonic() >= deadline:
            raise RuntimeError("timed out waiting for " + description)
        time.sleep(0.05)


def stop(p, kill=False):
    if p is None or p.poll() is not None:
        return
    if kill:
        p.kill()
    else:
        p.terminate()
    try:
        p.wait(timeout=15)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait(timeout=5)
        raise


def card(snapshot, bdf=A):
    return next(d for d in snapshot["devices"] if d["identity"]["bdf"] == bdf)


def value(settings, kind, **scope):
    return next(s for s in settings if s["kind"] == kind and
                all(s.get(k) == v for k, v in scope.items()))


class Rig:
    def __init__(self, base, driver):
        self.base = base
        self.bin = binaries()
        self.driver = driver
        self.sim_socket = str(base / "device.sock")
        self.socket = str(base / "isgd.sock")
        self.env = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS="unix:path=" + str(base / "no-bus"))
        self.sim = None
        self.daemon = None
        self.log = open(str(base / "process.log"), "w+", encoding="utf-8")

    @property
    def daemon_args(self):
        return [self.bin["isgd"], "--sim", "--socket", self.socket, "--sim-socket",
                self.sim_socket, "--state-dir", str(self.base / "control")]

    @property
    def sim_args(self):
        return [self.bin["isg-sim"], "serve", "--driver", str(self.driver), "--socket",
                self.sim_socket, "--state-dir", str(self.base / "equipment")]

    def launch(self, argv):
        return subprocess.Popen(argv, env=self.env, stdout=self.log, stderr=self.log)

    def start_sim(self):
        self.sim = self.launch(self.sim_args)
        until(lambda: Path(self.sim_socket).is_socket(), "device socket", live=self.sim)

    def start(self, *extra_args):
        self.daemon = self.launch(self.daemon_args + list(extra_args))
        # A killed controller leaves its socket inode behind. Wait for the new listener.
        import socket
        def listening():
            with socket.socket(socket.AF_UNIX) as s:
                return s.connect_ex(self.socket) == 0
        until(listening, "controller socket", live=self.daemon)
        caps = self.ctl("probe-caps")
        equal(caps["mode"], "sim", "explicit virtual backend")
        return caps

    def ctl(self, *args, **kwargs):
        return json.loads(command([self.bin["isgctl"], "--socket", self.socket, "--json"] +
                                  list(args), **kwargs))

    def program(self, event, bdf=A, rc=0):
        command([self.bin["isg-sim"], "program", "--socket", self.sim_socket, "--device",
                 bdf, "--event", json.dumps(event)], rc=rc)

    def inject(self, kind, bdf=A, **params):
        return self.ctl("sim-inject", "--device", bdf, "--fault", json.dumps(dict(params, kind=kind)))

    def observe(self):
        return json.loads(command([self.bin["isg-sim"], "inspect", "--socket", self.sim_socket]))

    def apply(self, tx, *args, **kwargs):
        return self.ctl("apply", "--transaction", tx, "--device", kwargs.pop("bdf", A), *args, **kwargs)

    def status(self, bdf=A):
        return self.ctl("status", "--device", bdf)

    def recover(self, rc=0):
        return command(self.daemon_args + ["--recover-fans"], rc=rc, env=self.env)


@contextlib.contextmanager
def rig(driver=570, start=True):
    # Volatile storage keeps simulator journals off disk in slow full-system VMs.
    parent = "/run" if os.geteuid() == 0 else None
    with tempfile.TemporaryDirectory(prefix="isg-e2e-", dir=parent) as base:
        s = Rig(Path(base), driver)
        try:
            s.start_sim()
            if start:
                s.start()
            yield s
        except BaseException:
            s.log.flush()
            s.log.seek(0)
            print(s.log.read()[-5000:], file=sys.stderr)
            raise
        finally:
            try:
                stop(s.daemon)
            finally:
                stop(s.sim)
                s.log.close()


def scenarios():
    data = json.loads((HERE / "scenarios.json").read_text(encoding="utf-8"))
    return {v["id"]: v for v in data["cases"]}


def suite(name, cases):
    chosen = sys.argv[1:]
    if len(set(chosen)) != len(chosen) or set(chosen) - {k for k, _ in cases}:
        raise SystemExit("unknown or duplicate case; choose from " + ", ".join(k for k, _ in cases))
    start = time.monotonic()
    passed, failed = [], []
    for case, test in cases:
        if chosen and case not in chosen:
            continue
        when = time.monotonic()
        try:
            test()
            passed.append(case)
            status = "passed"
        except Exception:
            traceback.print_exc()
            failed.append(case)
            status = "failed"
        print(json.dumps(dict(suite=name, case=case, status=status,
                              seconds=round(time.monotonic() - when, 3))), flush=True)
    print(json.dumps(dict(suite=name, passed=len(passed), failed=len(failed), total=len(passed) + len(failed),
                          failed_cases=failed, seconds=round(time.monotonic() - start, 3))), flush=True)
    return int(bool(failed))
