"""Inspect a real socket-activated worker on a booted, packaged Linux system."""

import argparse
import collections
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
SYSTEMD_BUS = "org.freedesktop.systemd1"
SYSTEMD_PATH = "/org/freedesktop/systemd1"
MANAGER_IFACE = "org.freedesktop.systemd1.Manager"
UNIT_IFACE = "org.freedesktop.systemd1.Unit"
SERVICE_IFACE = "org.freedesktop.systemd1.Service"
PROPS_IFACE = "org.freedesktop.DBus.Properties"
DIRECT_START_PROBE = "isg-compute@direct-start-probe.service"
IPC_RUN_DIRS = ("/run/isg", "/run/isg-compute", "/run/isg-sim", "/run/dbus")
INCOMING_RUN_MOUNTS = ("/run/systemd/incoming", "/run/host/incoming")
Mount = collections.namedtuple("Mount", "mount_id parent_id dev mount_root mount_point opts fstype")


def check(condition, message):
    if not condition:
        raise ValueError(message)


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--allow-video-group",
        action="store_true",
        default=False,
        help="expect opt-in video supplementary group from a unit drop-in while NSS stays render-only",
    )
    return parser.parse_args()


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


def service_identity(allow_video_group=False):
    account = pwd.getpwnam("isg-compute")
    group = grp.getgrnam("isg-compute").gr_gid
    render = grp.getgrnam("render").gr_gid
    admin = grp.getgrnam("isg-admin").gr_gid
    check(len({0, group, render, admin}) == 4,
          "root, render, compute and authorization groups must be distinct")
    check(account.pw_uid > 0 and account.pw_gid == group, "invalid compute service account")
    nss_groups = set(os.getgrouplist("isg-compute", group))
    check(nss_groups <= {group, render},
          "isg-compute has unexpected NSS supplementary groups: {!r}".format(sorted(nss_groups)))
    video = None
    if allow_video_group:
        video = grp.getgrnam("video").gr_gid
        check(video > 0 and len({0, group, render, admin, video}) == 5,
              "root, render, video, compute and authorization groups must be distinct")
    return account.pw_uid, group, render, video


def check_host_sockets():
    observed = {}
    for path in (Path("/run/isg/isgd.sock"), ENDPOINT):
        check(stat.S_ISSOCK(path.lstat().st_mode), "missing host socket " + str(path))
        observed[str(path)] = True
    dbus_socket = Path("/run/dbus/system_bus_socket")
    check(stat.S_ISSOCK(dbus_socket.stat().st_mode), "missing host D-Bus socket " + str(dbus_socket))
    observed[str(dbus_socket)] = True
    sim_active = subprocess.call(["systemctl", "is-active", "--quiet", "isg-sim.service"], timeout=10) == 0
    if sim_active:
        sim_socket = Path("/run/isg-sim/device.sock")
        check(stat.S_ISSOCK(sim_socket.lstat().st_mode), "missing active simulator socket " + str(sim_socket))
        observed[str(sim_socket)] = True
    return observed


def is_inaccessible_ro(entry):
    return "/systemd/inaccessible/" in entry.mount_root and "ro" in entry.opts


def is_ipc_run_path(mount_point):
    for ipc_dir in IPC_RUN_DIRS:
        if mount_point == ipc_dir or mount_point.startswith(ipc_dir + "/"):
            return True
    return False


def is_private_systemd_helper_mount(entry, init_run_dev, unit_name=None):
    if is_ipc_run_path(entry.mount_point) or entry.fstype != "tmpfs" or "ro" not in entry.opts:
        return False
    if entry.mount_point in INCOMING_RUN_MOUNTS:
        if entry.dev != init_run_dev:
            return True
        if unit_name is not None:
            return entry.mount_root == "/systemd/propagate/" + unit_name
        return entry.mount_root.startswith("/systemd/propagate/isg-compute@")
    if entry.mount_point == "/run/credentials" or entry.mount_point.startswith("/run/credentials/"):
        return (
            entry.dev != init_run_dev
            or entry.mount_root.startswith("/systemd/credentials/")
            or entry.mount_root.startswith("/systemd/inaccessible/")
        )
    return False


def parse_mountinfo(path, label):
    mounts = []
    for line in path.read_text().splitlines():
        left, sep, right = line.partition(" - ")
        check(sep == " - ", "malformed {} mountinfo line".format(label))
        left_fields = left.split()
        right_fields = right.split()
        check(len(left_fields) >= 6 and len(right_fields) >= 1,
              "incomplete {} mountinfo line".format(label))
        mounts.append(Mount(
            int(left_fields[0]),
            int(left_fields[1]),
            left_fields[2],
            left_fields[3],
            left_fields[4],
            left_fields[5].split(","),
            right_fields[0],
        ))
    return mounts


def active_run_mount(mounts, label):
    run_mounts = [m for m in mounts if m.mount_point == "/run"]
    check(bool(run_mounts), "missing /run mount in {} mountinfo".format(label))
    run_ids = {m.mount_id for m in run_mounts}
    shadowed = {m.parent_id for m in run_mounts if m.parent_id in run_ids}
    active_runs = [m for m in run_mounts if m.mount_id not in shadowed]
    check(len(active_runs) == 1, "ambiguous active /run mount in {} mountinfo".format(label))
    return active_runs[0], bool(shadowed)


def check_namespace_isolation(proc, host_root=Path("/"), init_proc=Path("/proc/1"), unit_name=None):
    for ns in ("mnt", "net"):
        worker_ns = os.readlink(str(proc / "ns" / ns))
        init_ns = os.readlink(str(init_proc / "ns" / ns))
        check(worker_ns != init_ns, "worker shares PID 1 " + ns + " namespace")
    init_mounts = parse_mountinfo(init_proc / "mountinfo", "PID 1")
    init_run_mount, _ = active_run_mount(init_mounts, "PID 1")
    init_run_dev = init_run_mount.dev
    mounts = parse_mountinfo(proc / "mountinfo", "worker")
    run_mount, has_shadowed_run = active_run_mount(mounts, "worker")
    check(run_mount.fstype == "tmpfs" and "ro" in run_mount.opts,
          "worker /run is not a read-only tmpfs mount: {!r}".format(run_mount))
    overmounted_run = has_shadowed_run or (run_mount.dev != init_run_dev)
    by_id = {m.mount_id: m for m in mounts}

    def under_active_run(entry):
        seen = set()
        current = entry.parent_id
        while current in by_id and current not in seen:
            if current == run_mount.mount_id:
                return True
            seen.add(current)
            current = by_id[current].parent_id
        return False

    active_children = [entry for entry in mounts
                       if entry.mount_id != run_mount.mount_id and under_active_run(entry)]
    masked_ipc = set()
    if overmounted_run:
        for entry in active_children:
            if is_ipc_run_path(entry.mount_point):
                check(is_inaccessible_ro(entry),
                      "non-inaccessible worker mount at IPC path: {} ({})".format(
                          entry.mount_point, entry.mount_root))
                if entry.mount_point in IPC_RUN_DIRS:
                    masked_ipc.add(entry.mount_point)
            elif entry.mount_point == "/run/udev/data":
                check("ro" in entry.opts, "worker /run/udev/data mount is not read-only")
            elif is_inaccessible_ro(entry):
                pass
            elif is_private_systemd_helper_mount(entry, init_run_dev, unit_name):
                pass
            else:
                raise ValueError("unexpected worker mount under /run: {} ({}, dev={}, fstype={})".format(
                    entry.mount_point, entry.mount_root, entry.dev, entry.fstype))
    else:
        for entry in active_children:
            if entry.mount_point == "/run/udev/data":
                check("ro" in entry.opts, "worker /run/udev/data mount is not read-only")
            if is_ipc_run_path(entry.mount_point):
                check(is_inaccessible_ro(entry),
                      "non-inaccessible worker mount at IPC path: {} ({})".format(
                          entry.mount_point, entry.mount_root))
                if entry.mount_point in IPC_RUN_DIRS:
                    masked_ipc.add(entry.mount_point)
        required_ipc = ["/run/isg", "/run/isg-compute", "/run/dbus"]
        if (host_root / "run/isg-sim").exists():
            required_ipc.append("/run/isg-sim")
        for ipc_dir in required_ipc:
            check(ipc_dir in masked_ipc,
                  "worker IPC directory is not masked as inaccessible: " + ipc_dir)
    return {
        "mount_isolated": True,
        "net_isolated": True,
        "overmounted_run": overmounted_run,
        "worker_run_dev": run_mount.dev,
        "init_run_dev": init_run_dev,
        "run_fstype": run_mount.fstype,
        "run_children": sorted(entry.mount_point for entry in active_children),
        "masked_ipc_dirs": sorted(masked_ipc),
    }


def worker_snapshot(credentials, identity, allow_video_group=False):
    pid, uid, gid = credentials
    expected_uid, group, render, video = identity
    check(pid > 1 and uid == expected_uid and gid == group, "wrong credentialed worker account")
    proc = Path("/proc") / str(pid)
    birth = start_ticks(proc)
    check(os.path.samefile(str(proc / "exe"), str(WORKER)), "worker is running a different executable")
    status = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines() if ":" in line)
    for key, expected in (("Uid", uid), ("Gid", gid)):
        check(status[key].split() == [str(expected)] * 4, "unexpected effective or saved " + key)
    extra = {int(g) for g in status["Groups"].split()}
    if allow_video_group:
        check({render, video}.issubset(extra) and not extra - {group, render, video},
              "unexpected worker supplementary groups with --allow-video-group")
    else:
        check(render in extra and not extra - {group, render}, "unexpected worker supplementary groups")
    for field in ("CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"):
        check(int(status[field], 16) == 0, "nonempty " + field)
    check(status["NoNewPrivs"].strip() == "1" and status["Seccomp"].strip() == "2", "worker sandbox inactive")
    scopes = {part for line in (proc / "cgroup").read_text().splitlines()
              for part in line.split(":", 2)[2].split("/") if re.fullmatch(r"isg-compute@.+\.service", part)}
    check(len(scopes) == 1, "worker has no unique systemd instance")
    unit_name = scopes.pop()
    namespaces = check_namespace_isolation(proc, unit_name=unit_name)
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
    for hidden in ("dev/nvidiactl", "dev/kfd", "dev/mem", "dev/port",
                   "dev/dri/card0", "dev/video0", "dev/fb0",
                   "run/isg/isgd.sock", "run/isg-compute/worker.sock",
                   "run/isg-sim/device.sock", "run/dbus/system_bus_socket"):
        try:
            (root / hidden).lstat()
        except FileNotFoundError:
            continue
        raise ValueError("unexpected private namespace entry " + hidden)
    return proc, birth, dict(pid=pid, uid=uid, gid=gid, unit=unit_name,
                             selinux=context, visible_render_nodes=sorted(nodes),
                             namespace_isolation=namespaces)


def unit_state(unit):
    response = subprocess.check_output(["systemctl", "show", "-p", "MainPID", "-p", "ActiveState", unit],
                                       universal_newlines=True, timeout=10)
    return dict(line.split("=", 1) for line in response.splitlines())


def open_systemd():
    try:
        import dbus
    except ImportError as exc:
        raise ValueError("python3-dbus is required for systemd D-Bus verification: {}".format(exc))
    try:
        bus = dbus.SystemBus(private=True)
        manager = dbus.Interface(bus.get_object(SYSTEMD_BUS, SYSTEMD_PATH), MANAGER_IFACE)
        return dbus, bus, manager
    except dbus.DBusException as exc:
        raise ValueError("cannot connect to systemd on the system bus: {}".format(exc))


def unit_exit_properties(dbus, bus, manager, unit_name):
    try:
        unit_path = manager.GetUnit(unit_name)
        props = dbus.Interface(bus.get_object(SYSTEMD_BUS, unit_path), PROPS_IFACE)
        active = str(props.Get(UNIT_IFACE, "ActiveState"))
        service = props.GetAll(SERVICE_IFACE)
    except dbus.DBusException as exc:
        raise ValueError("systemd D-Bus query failed for {}: {}".format(unit_name, exc))
    return {
        "ActiveState": active,
        "MainPID": int(service["MainPID"]),
        "ExecMainCode": int(service["ExecMainCode"]),
        "ExecMainStatus": int(service["ExecMainStatus"]),
        "Result": str(service["Result"]),
    }


def reset_failed_unit(dbus, manager, unit_name):
    try:
        manager.ResetFailedUnit(unit_name)
    except dbus.DBusException as exc:
        name = exc.get_dbus_name() or ""
        if name not in ("org.freedesktop.systemd1.NoSuchUnit", "org.freedesktop.systemd1.UnitNotFailed"):
            raise ValueError("ResetFailedUnit failed for {}: {}".format(unit_name, exc))


def check_direct_start_fails_closed():
    dbus, bus, manager = open_systemd()
    ref_held = False
    try:
        try:
            manager.RefUnit(DIRECT_START_PROBE)
            ref_held = True
            manager.StartUnit(DIRECT_START_PROBE, "replace")
        except dbus.DBusException as exc:
            raise ValueError("direct StartUnit probe call failed: {}".format(exc))
        deadline = time.monotonic() + 10.0
        props = None
        while time.monotonic() < deadline:
            props = unit_exit_properties(dbus, bus, manager, DIRECT_START_PROBE)
            if (props["ActiveState"] in ("inactive", "failed")
                    and props["MainPID"] == 0
                    and props["ExecMainCode"] != 0):
                break
            time.sleep(0.05)
        else:
            raise ValueError("direct StartUnit probe did not reach terminal state: {!r}".format(props))
        check(props["ActiveState"] == "failed",
              "direct StartUnit probe did not enter failed state: {!r}".format(props))
        check(props["ExecMainCode"] == 1 and props["ExecMainStatus"] != 0,
              "direct StartUnit probe did not fail closed with nonzero exit status: {!r}".format(props))
        check(props["Result"] == "exit-code",
              "unexpected direct StartUnit probe result: {!r}".format(props))
        check(unit_state("isg-compute.socket").get("ActiveState") == "active",
              "isg-compute.socket became inactive during direct StartUnit probe")
        reset_failed_unit(dbus, manager, DIRECT_START_PROBE)
        try:
            manager.UnrefUnit(DIRECT_START_PROBE)
            ref_held = False
        except dbus.DBusException as exc:
            raise ValueError("UnrefUnit failed for {}: {}".format(DIRECT_START_PROBE, exc))
    finally:
        if ref_held:
            try:
                reset_failed_unit(dbus, manager, DIRECT_START_PROBE)
            except Exception:
                pass
            try:
                manager.UnrefUnit(DIRECT_START_PROBE)
            except Exception:
                pass
        bus.close()
    final_probe = unit_state(DIRECT_START_PROBE)
    check(final_probe.get("MainPID") == "0" and final_probe.get("ActiveState") == "inactive",
          "direct StartUnit probe remained active or failed after cleanup: {!r}".format(final_probe))
    return props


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
    args = parse_args()
    check(os.geteuid() == 0, "requires the root package-test account")
    access = {}
    for path, kind, mode in ((ENDPOINT.parent, stat.S_ISDIR, 0o700), (ENDPOINT, stat.S_ISSOCK, 0o600)):
        observed = path.lstat()
        check(kind(observed.st_mode) and stat.S_IMODE(observed.st_mode) == mode and
              observed.st_uid == observed.st_gid == 0, "invalid ownership or mode on " + str(path))
        access[str(path)] = {"mode": format(mode, "04o"), "uid": observed.st_uid, "gid": observed.st_gid}
    host_sockets = check_host_sockets()
    ordinary = check_ordinary_socket_access()
    controller = unit_state("isgd.service")["MainPID"]
    check(controller.isdigit() and int(controller) > 1, "controller inactive before worker activation")
    # Finish NSS lookups and D-Bus setup before the worker starts its pre-job handshake timer.
    identity = service_identity(args.allow_video_group)
    dbus, bus, manager = open_systemd()
    ref_held = False
    unit_name = None
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(20)
            stream.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
            stream.connect(str(ENDPOINT))
            sender = hello(stream)
            stream.sendall(b'{"type":"hello"}\n')
            check(hello(stream) == sender, "worker sender changed during acknowledgment")
            proc, birth, result = worker_snapshot(sender, identity, args.allow_video_group)
            unit_name = result["unit"]
            try:
                manager.RefUnit(unit_name)
                ref_held = True
            except dbus.DBusException as exc:
                raise ValueError("RefUnit failed for {}: {}".format(unit_name, exc))
            running = unit_exit_properties(dbus, bus, manager, unit_name)
            check(running["ActiveState"] == "active" and running["MainPID"] == sender[0],
                  "activated unit MainPID differs from the live kernel sender")
        # Disconnect before Start. RefUnit keeps exit evidence intact across CollectMode=inactive-or-failed.
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            try:
                gone = start_ticks(proc) != birth
            except FileNotFoundError:
                gone = True
            if gone:
                pinned = unit_exit_properties(dbus, bus, manager, unit_name)
                if pinned["MainPID"] == 0 and pinned["ActiveState"] in ("inactive", "failed"):
                    break
            time.sleep(0.05)
        else:
            raise ValueError("original worker or activated unit survived disconnect")
        time.sleep(0.2)
        pinned = unit_exit_properties(dbus, bus, manager, unit_name)
        check(pinned["ActiveState"] == "inactive" and pinned["MainPID"] == 0,
              "RefUnit did not preserve clean inactive state: {!r}".format(pinned))
        check(pinned["ExecMainCode"] == 1 and pinned["ExecMainStatus"] == 0
              and pinned["Result"] == "success",
              "RefUnit did not retain clean exit evidence: {!r}".format(pinned))
        try:
            manager.UnrefUnit(unit_name)
            ref_held = False
        except dbus.DBusException as exc:
            raise ValueError("UnrefUnit failed for {}: {}".format(unit_name, exc))
    finally:
        if ref_held and unit_name is not None:
            try:
                manager.UnrefUnit(unit_name)
            except Exception:
                pass
        bus.close()
    scope = unit_state(unit_name)
    check(scope.get("MainPID") == "0" and scope.get("ActiveState") == "inactive",
          "unit state unexpected after UnrefUnit: {!r}".format(scope))
    probe = check_direct_start_fails_closed()
    check(unit_state("isgd.service") == {"MainPID": controller, "ActiveState": "active"},
          "controller restarted or exited during worker cleanup")
    loaded = (Path("/proc") / controller / "maps").read_text()
    check(not re.search(r"/libvulkan[^/\s]*\.so", loaded), "controller loaded a Vulkan library")
    result.update(disconnected_worker_exited=True, final_unit_state=scope["ActiveState"],
                  controller_pid=int(controller), active_main_pid=int(running["MainPID"]),
                  private_endpoint_files=access, host_sockets=host_sockets,
                  ordinary_peer=ordinary, allow_video_group=args.allow_video_group,
                  ref_unit_exit=pinned, direct_start_probe=probe)
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, struct.error, subprocess.SubprocessError) as exc:
        sys.exit("Installed compute worker: {}".format(exc))
