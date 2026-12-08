"""Read effective kernel access decisions without opening a HID or generating a denial."""

import ctypes
import os
import socket
import struct
import sys
from pathlib import Path


class Decision(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint32) for name in
                ("allowed", "decided", "auditallow", "auditdeny", "seqno", "flags")]


def kernel_policy():
    library = ctypes.CDLL("libselinux.so.1", use_errno=True)
    library.string_to_security_class.argtypes = [ctypes.c_char_p]
    library.string_to_security_class.restype = ctypes.c_uint16
    library.string_to_av_perm.argtypes = [ctypes.c_uint16, ctypes.c_char_p]
    library.string_to_av_perm.restype = ctypes.c_uint32
    library.security_compute_av_flags_raw.argtypes = [
        ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint16, ctypes.c_uint32,
        ctypes.POINTER(Decision),
    ]
    library.security_compute_av_flags_raw.restype = ctypes.c_int
    for read_context in (library.getfilecon_raw, library.lgetfilecon_raw):
        read_context.argtypes = [ctypes.c_char_p, ctypes.POINTER(ctypes.c_char_p)]
        read_context.restype = ctypes.c_int
    library.freecon.argtypes = [ctypes.c_char_p]
    library.freecon.restype = None
    return library


def context_type(context):
    fields = context.decode("ascii").split(":", 3)
    if len(fields) < 3 or not fields[2]:
        raise ValueError("invalid security context {!r}".format(context))
    return fields[2]


def file_context(library, path, follow=True):
    value = ctypes.c_char_p()
    read_context = library.getfilecon_raw if follow else library.lgetfilecon_raw
    if read_context(os.fsencode(path), ctypes.byref(value)) < 0:
        raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()), str(path))
    try:
        return value.value
    finally:
        library.freecon(value)


def check_access(library, source, target, kind, allowed, denied):
    cls = library.string_to_security_class(kind.encode("ascii"))
    if not cls:
        raise ValueError("unknown security class " + kind)
    for expected, permissions in ((True, allowed.split()), (False, denied.split())):
        for name in permissions:
            bit = library.string_to_av_perm(cls, name.encode("ascii"))
            if not bit:
                raise ValueError("unknown permission {}:{}".format(kind, name))
            result = Decision()
            if library.security_compute_av_flags_raw(source, target, cls, bit, ctypes.byref(result)) < 0:
                raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()), target)
            # AVD_FLAGS_PERMISSIVE in libselinux's access-vector decision ABI.
            if result.flags & 1:
                raise ValueError("permissive source domain " + source.decode())
            if bool(result.allowed & bit) != expected:
                raise ValueError("kernel decision {} -> {}:{} {} expected allowed={}".format(
                    source.decode(), target.decode(), kind, name, expected))
    print("{} {}:{} allowed=[{}] denied=[{}]".format(
        context_type(source), context_type(target), kind, allowed, denied))


def check_live_peers(library, daemon_pid, provider_pid):
    if daemon_pid <= 0 or provider_pid <= 0 or daemon_pid == provider_pid:
        raise ValueError("expected two distinct live systemd MainPIDs")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(5)
        client.connect("/run/isg/isgd.sock")
        credentials = client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
        peer_pid, _, _ = struct.unpack("3i", credentials)
        if peer_pid != daemon_pid:
            raise ValueError("controller socket peer PID {} differs from MainPID {}".format(peer_pid, daemon_pid))
        daemon_proc = Path("/proc") / str(daemon_pid)
        provider_proc = Path("/proc") / str(provider_pid)
        daemon = (daemon_proc / "attr/current").read_bytes().rstrip(b"\0\n")
        provider = (provider_proc / "attr/current").read_bytes().rstrip(b"\0\n")
        if context_type(daemon) != "isgd_t" or context_type(provider) != "isg_plugin_t":
            raise ValueError("unexpected running process contexts {!r} and {!r}".format(daemon, provider))
        print("isgd.service socket peer PID={} SELinux={}".format(peer_pid, daemon.decode()))
        print("Managed provider PID={} SELinux={}".format(provider_pid, provider.decode()))
        directory = file_context(library, provider_proc)
        status = file_context(library, provider_proc / "status")
        print("{} SELinux={}".format(provider_proc, directory.decode()))
        print("{}/status SELinux={}".format(provider_proc, status.decode()))
        for target, kind, allow, deny in ((directory, "dir", "search", "add_name remove_name write"),
                                          (status, "file", "getattr open read", "append setattr write")):
            if context_type(target) != context_type(provider):
                raise ValueError("unexpected provider procfs label {!r}".format(target))
            check_access(library, daemon, target, kind, allow, deny)
        check_access(library, daemon, provider, "process", "", "ptrace")
        manager = Path("/proc/1/attr/current").read_bytes().rstrip(b"\0\n")
        if context_type(manager) != "init_t":
            raise ValueError("unexpected system manager domain {!r}".format(manager))
        for path, kind, allowed, denied in (
                ("/proc/1", "dir", "search", ""), ("/proc/1/root", "lnk_file", "read", ""),
                ("/proc/1/environ", "file", "", "open read"), ("/proc/1/sched", "file", "", "open read"),
                ("/usr/bin/systemctl", "file", "", "execute execute_no_trans"),
                ("/run/dbus/system_bus_socket", "sock_file", "write", ""),
                ("/run/systemd/private", "sock_file", "", "write"),
                ("/etc/systemd/system/isg-plugin-labpsu.service", "service", "start stop status", ""),
                ("/usr/lib/systemd/system/systemd-journald.service", "service", "", "start stop")):
            target = file_context(library, path, follow=kind != "lnk_file")
            print("{} SELinux={}".format(path, target.decode()))
            check_access(library, daemon, target, kind, allowed, denied)
        check_access(library, daemon, manager, "process", "", "ptrace")
        check_access(library, daemon, manager, "dbus", "send_msg", "")
        check_access(library, manager, daemon, "dbus", "send_msg", "")
        controller_unit = file_context(library, "/usr/lib/systemd/system/isgd.service")
        if context_type(controller_unit) != "isgd_unit_t":
            raise ValueError("unexpected installed isgd unit type {!r}".format(controller_unit))
        check_access(library, daemon, controller_unit, "service", "status", "start stop")
        check_access(library, daemon, controller_unit, "file", "", "open read")
        check_access(library, daemon, b"system_u:object_r:systemd_unit_file_t:s0", "service", "", "start stop status")
        # EL8's native audit records identify the root filesystem superblock as fs_t.
        check_access(library, daemon, b"system_u:object_r:fs_t:s0", "filesystem", "", "getattr")
    return provider


def main():
    library = kernel_policy()
    source = b"system_u:system_r:isg_plugin_t:s0"
    if sys.argv[1:]:
        if len(sys.argv) != 4 or sys.argv[1] != "--live-peers":
            raise ValueError("expected --live-peers CONTROLLER_MAIN_PID PROVIDER_MAIN_PID")
        source = check_live_peers(library, int(sys.argv[2]), int(sys.argv[3]))
    for domain in ("isgd_t", "isg_sim_t"):
        subject = ("system_u:system_r:" + domain + ":s0").encode("ascii")
        check_access(library, subject, subject, "process", "getattr", "")
    for target, kind, allowed, denied in (
        ("isg_plugin_hid_device_t", "chr_file", "getattr open read", "write append ioctl map"),
        ("isg_plugin_input_t", "file", "getattr open read", "append create setattr unlink write"),
        ("isg_plugin_socket_t", "sock_file", "getattr write", "create setattr unlink"),
        ("isgd_socket_t", "sock_file", "", "write"),
        ("isg_sim_runtime_t", "sock_file", "", "write"),
        ("xserver_misc_device_t", "chr_file", "", "write ioctl"),
        ("sysfs_t", "file", "getattr open read", "write"),
        ("sysfs_t", "filesystem", "getattr", ""),
    ):
        context = ("system_u:object_r:" + target + ":s0").encode("ascii")
        check_access(library, source, context, kind, allowed, denied)
    print("Kernel access decisions confirm enforcing domains isgd_t, isg_sim_t and isg_plugin_t.")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError) as exc:
        sys.exit("Provider policy check: {}".format(exc))
