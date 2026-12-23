"""Inspect a real socket-activated worker on a booted, packaged Linux system."""

import errno
import grp
import json
import os
import pwd
import re
import socket
import stat
import struct
import subprocess
import sys
import time
from pathlib import Path


ENDPOINT = Path("/run/isg-compute/worker.sock")
WORKER = Path("/usr/libexec/isg/isg-compute-worker")
CREDENTIALS = struct.Struct("=iII")


def check(condition, message):
    if not condition:
        raise ValueError(message)


def hello(stream):
    received = bytearray()
    sender = None
    while b"\n" not in received:
        data, control, flags, _ = stream.recvmsg(65536 - len(received), socket.CMSG_SPACE(CREDENTIALS.size))
        check(data and not flags & socket.MSG_CTRUNC, "incomplete worker handshake")
        credentials = [CREDENTIALS.unpack(value) for level, kind, value in control
                       if (level, kind) == (socket.SOL_SOCKET, socket.SCM_CREDENTIALS)]
        check(len(credentials) == 1, "missing or duplicate kernel sender credentials")
        if sender is not None:
            check(sender == credentials[0], "worker sender changed within a frame")
        sender = credentials[0]
        received.extend(data)
        check(len(received) < 65536 or received.endswith(b"\n"), "overlength worker handshake")
    check(received.count(b"\n") == 1 and received.endswith(b"\n") and
          json.loads(received.decode("utf-8")) == {"type": "hello"}, "unexpected pre-job frame")
    return sender


def start_ticks(proc):
    return (proc / "stat").read_text().rsplit(") ", 1)[1].split()[19]


def service_identity():
    account = pwd.getpwnam("isg-compute")
    group = grp.getgrnam("isg-compute").gr_gid
    render = grp.getgrnam("render").gr_gid
    check(len({0, group, render, grp.getgrnam("isg-admin").gr_gid}) == 4,
          "root, render, compute and authorization groups must be distinct")
    check(account.pw_uid > 0 and account.pw_gid == group, "invalid compute service account")
    return account.pw_uid, group, render


def worker_snapshot(credentials, identity):
    pid, uid, gid = credentials
    expected_uid, group, render = identity
    check(pid > 1 and uid == expected_uid and gid == group, "wrong credentialed worker account")
    proc = Path("/proc") / str(pid)
    birth = start_ticks(proc)
    check(os.path.samefile(str(proc / "exe"), str(WORKER)), "worker is running a different executable")
    status = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
    for key, expected in (("Uid", uid), ("Gid", gid)):
        check(status[key].split() == [str(expected)] * 4, "unexpected effective or saved " + key)
    extra = {int(g) for g in status["Groups"].split()}
    check(render in extra and not extra - {group, render}, "unexpected worker supplementary groups")
    for field in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
        check(int(status[field], 16) == 0, "nonempty " + field)
    check(status["NoNewPrivs"].strip() == "1" and status["Seccomp"].strip() == "2", "worker sandbox inactive")
    scopes = {part for line in (proc / "cgroup").read_text().splitlines()
              for part in line.split(":", 2)[2].split("/") if re.fullmatch(r"isg-compute@.+\.service", part)}
    check(len(scopes) == 1, "worker has no unique systemd instance")
    context = None
    enforce = Path("/sys/fs/selinux/enforce")
    if enforce.exists() and enforce.read_text().strip() == "1":
        context = (proc / "attr/current").read_bytes().rstrip(b"\0\n").decode("ascii")
        check(context.split(":")[2] == "isg_compute_t", "unconfined or mislabeled hardware worker")
    root = proc / "root"
    nodes = []
    for node in (root / "dev/dri").glob("*"):
        number = re.fullmatch(r"renderD([0-9]+)", node.name)
        check(number and 128 <= int(number.group(1)) <= 191 and not node.is_symlink(),
              "unexpected DRM node " + node.name)
        device = node.stat()
        check(stat.S_ISCHR(device.st_mode) and device.st_rdev == (Path("/dev/dri") / node.name).stat().st_rdev,
              "render binding differs from its host device")
        nodes.append(node.name)
    for hidden in ("dev/nvidiactl", "dev/kfd", "dev/mem", "dev/port", "run/isg/isgd.sock",
                   "run/isg-compute/worker.sock", "run/isg-sim/device.sock", "run/dbus/system_bus_socket"):
        try:
            (root / hidden).lstat()
        except FileNotFoundError:
            continue
        raise ValueError("unexpected private namespace entry " + hidden)
    return proc, birth, dict(pid=pid, uid=uid, gid=gid, unit=scopes.pop(),
                             selinux=context, visible_render_nodes=sorted(nodes))


def unit_state(unit):
    response = subprocess.check_output(["systemctl", "show", "-p", "MainPID", "-p", "ActiveState", unit],
                                       universal_newlines=True, timeout=10)
    return dict(line.split("=", 1) for line in response.splitlines())


def check_ordinary_socket_access():
    account = pwd.getpwnam("nobody")
    check(account.pw_uid != 0 and account.pw_gid != 0, "expected an ordinary account")
    child = os.fork()
    if child == 0:
        try:
            os.setgroups([])
            os.setgid(account.pw_gid)
            os.setuid(account.pw_uid)
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
                stream.settimeout(5)
                outcome = stream.connect_ex(str(ENDPOINT))
        except Exception:
            os._exit(255)
        os._exit(outcome if 0 <= outcome < 255 else 255)
    _, status = os.waitpid(child, 0)
    check(os.WIFEXITED(status) and os.WEXITSTATUS(status) == errno.EACCES,
          "ordinary account did not receive EACCES on the private endpoint")
    return {"uid": account.pw_uid, "gid": account.pw_gid, "connect_errno": errno.EACCES}


def main():
    check(os.geteuid() == 0, "requires the root package-test account")
    access = {}
    for path, kind, mode in ((ENDPOINT.parent, stat.S_ISDIR, 0o700), (ENDPOINT, stat.S_ISSOCK, 0o600)):
        observed = path.lstat()
        check(kind(observed.st_mode) and stat.S_IMODE(observed.st_mode) == mode and
              observed.st_uid == observed.st_gid == 0, "invalid ownership or mode on " + str(path))
        access[str(path)] = {"mode": format(mode, "04o"), "uid": observed.st_uid, "gid": observed.st_gid}
    ordinary = check_ordinary_socket_access()
    controller = unit_state("isgd.service")["MainPID"]
    check(controller.isdigit() and int(controller) > 1, "controller inactive before worker activation")
    # Finish NSS lookups before the worker starts its pre-job handshake timer.
    identity = service_identity()
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(20)
        stream.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
        stream.connect(str(ENDPOINT))
        sender = hello(stream)
        stream.sendall(b'{"type":"hello"}\n')
        check(hello(stream) == sender, "worker sender changed during acknowledgment")
        proc, birth, result = worker_snapshot(sender, identity)
        running = unit_state(result["unit"])
        check(running.get("ActiveState") == "active" and running.get("MainPID") == str(sender[0]),
              "activated unit MainPID differs from the live kernel sender")
    # Disconnect before Start. This exercises the activation path on no-GPU hosts.
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        try:
            gone = start_ticks(proc) != birth
        except FileNotFoundError:
            gone = True
        if gone:
            scope = unit_state(result["unit"])
            if scope.get("MainPID") == "0" and scope.get("ActiveState") in ("inactive", "failed"):
                break
        time.sleep(0.05)
    else:
        raise ValueError("original worker or activated unit survived disconnect")
    check(unit_state("isgd.service") == {"MainPID": controller, "ActiveState": "active"},
          "controller restarted or exited during worker cleanup")
    loaded = (Path("/proc") / controller / "maps").read_text()
    check(not re.search(r"/libvulkan[^/\s]*\.so", loaded), "controller loaded a Vulkan library")
    result.update(disconnected_worker_exited=True, final_unit_state=scope["ActiveState"],
                  controller_pid=int(controller), active_main_pid=int(running["MainPID"]),
                  private_endpoint_files=access, ordinary_peer=ordinary)
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, struct.error, subprocess.CalledProcessError) as exc:
        sys.exit("Installed compute worker: {}".format(exc))
