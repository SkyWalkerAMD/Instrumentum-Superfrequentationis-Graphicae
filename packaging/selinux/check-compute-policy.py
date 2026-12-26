"""Check compute policy decisions without opening devices or signalling processes."""

import argparse
import ctypes
import os
import re
import runpy
import stat
import subprocess
import sys
from pathlib import Path


provider = runpy.run_path(str(Path(__file__).with_name("check-provider-policy.py")))
HARDWARE = "isg_compute_t"
SIMULATOR = "isg_compute_sim_t"
BROKER = "isgd_t"
MANAGER = "init_t"
DOMAINS = {HARDWARE, SIMULATOR, BROKER, MANAGER, "isg_sim_t", "isg_plugin_t", "system_dbusd_t"}
EXEC = "isg_compute_exec_t"
UNIT = "isg_compute_unit_t"
PARENT = "isg_compute_runtime_t"
SOCKET = "isg_compute_socket_t"
TRANSITIONS = (
    (MANAGER, EXEC, "process", None, HARDWARE),
    (BROKER, EXEC, "process", None, SIMULATOR),
    (MANAGER, "var_run_t", "dir", "isg-compute", PARENT),
    (MANAGER, PARENT, "sock_file", "worker.sock", SOCKET),
)


def context(label):
    if label == "user_t":
        return "user_u:user_r:user_t:s0"
    return "system_u:{}:{}:s0".format("system_r" if label in DOMAINS else "object_r", label)


def decisions():
    yield from (
        (MANAGER, HARDWARE, "process", "transition", ""),
        (MANAGER, HARDWARE, "process2", "nnp_transition", ""),
        (MANAGER, PARENT, "dir", "add_name create search setattr write", ""),
        (MANAGER, SOCKET, "sock_file", "create setattr unlink", ""),
        (BROKER, PARENT, "dir", "getattr search", "add_name remove_name write"),
        (BROKER, SOCKET, "sock_file", "getattr write", "create setattr unlink"),
        (BROKER, HARDWARE, "unix_stream_socket", "connectto", ""),
        (HARDWARE, MANAGER, "fd", "use", ""),
        (HARDWARE, MANAGER, "unix_stream_socket", "getattr getopt ioctl read setopt shutdown write", ""),
        (HARDWARE, HARDWARE, "unix_stream_socket", "getattr getopt ioctl read setopt shutdown write", "connectto"),
        (BROKER, MANAGER, "system", "status", ""),
        (BROKER, MANAGER, "dbus", "send_msg", ""),
        (MANAGER, BROKER, "dbus", "send_msg", ""),
        (BROKER, UNIT, "service", "start status stop", "reload enable disable"),
        (BROKER, UNIT, "file", "", "open read write"),
        (BROKER, "systemd_unit_file_t", "service", "", "start stop status"),
        (BROKER, "isgd_unit_t", "service", "status", "start stop"),
        (BROKER, "isg_plugin_unit_t", "service", "start stop status", ""),
        (BROKER, BROKER, "capability", "kill", "sys_ptrace"),
        (BROKER, HARDWARE, "process", "sigkill", "ptrace signal transition"),
        (BROKER, MANAGER, "process", "", "ptrace signal sigkill"),
        (BROKER, HARDWARE, "dir", "search", "add_name remove_name write"),
        (BROKER, HARDWARE, "file", "getattr open read", "append setattr write"),
        (BROKER, BROKER, "dir", "search", ""),
        (BROKER, BROKER, "lnk_file", "getattr read", ""),
        (BROKER, "cgroup_t", "dir", "getattr open read search", "add_name remove_name write"),
        (BROKER, "cgroup_t", "file", "getattr open read", "append setattr write"),
        (BROKER, "sysfs_t", "dir", "getattr open read search", "add_name remove_name write"),
        (BROKER, "sysfs_t", "lnk_file", "getattr read", ""),
        (BROKER, "sysfs_t", "file", "getattr open read", "append setattr write"),
        (BROKER, EXEC, "file", "execute getattr map open read", "execute_no_trans write"),
        (BROKER, SIMULATOR, "process", "sigkill transition", "ptrace"),
        (BROKER, SIMULATOR, "process2", "nnp_transition", ""),
        (SIMULATOR, BROKER, "process", "sigchld", "ptrace signal sigkill"),
        (SIMULATOR, BROKER, "fd", "use", ""),
        (SIMULATOR, BROKER, "fifo_file", "getattr read write", "create"),
        (HARDWARE, "device_t", "dir", "getattr open read search", "add_name remove_name write"),
        (HARDWARE, "etc_t", "dir", "getattr open read search", "add_name remove_name write"),
        (HARDWARE, "etc_t", "lnk_file", "getattr read", ""),
        (HARDWARE, "etc_t", "file", "getattr open read", "append create setattr unlink write"),
        (HARDWARE, "sysfs_t", "lnk_file", "getattr read", ""),
        (HARDWARE, "sysfs_t", "file", "getattr open read", "append setattr write"),
        (HARDWARE, "udev_var_run_t", "dir", "getattr open read search", "add_name remove_name write"),
        (HARDWARE, "udev_var_run_t", "file", "getattr open read", "append setattr write"),
        # EL8 assigns this type to primary and render nodes. PrivateDevices
        # and the literal bind/DeviceAllow lists in the service select minors.
        (HARDWARE, "dri_device_t", "chr_file", "getattr ioctl map open read write", "create setattr"),
        (SIMULATOR, "dri_device_t", "chr_file", "", "ioctl map open read write"),
    )
    for worker in (HARDWARE, SIMULATOR):
        yield worker, EXEC, "file", "entrypoint execute map open read", "execute_no_trans write"
        yield worker, "ld_so_t", "file", "execute getattr map open read", "write"
        yield worker, "lib_t", "file", "execute getattr map open read", "write"
        yield worker, "ld_so_cache_t", "file", "getattr map open read", "write"
        yield worker, worker, "process", "fork", "execmem setexec dyntransition"
        yield worker, worker, "capability", "", "dac_override kill net_admin sys_admin sys_module sys_ptrace sys_rawio"
        yield worker, BROKER, "unix_stream_socket", "", "connectto"
        yield worker, MANAGER, "dbus", "", "send_msg"
        yield worker, "systemd_unit_file_t", "service", "", "start stop status"
        yield worker, "cgroup_t", "file", "", "append setattr write"
        yield worker, "bin_t", "file", "", "execute execute_no_trans"
        for raw_device in ("device_t", "xserver_misc_device_t", "memory_device_t", "cpu_device_t",
                           "isg_plugin_hid_device_t", "usb_device_t"):
            yield worker, raw_device, "chr_file", "", "ioctl map open read write"
        for state in ("isgd_state_t", "isg_sim_state_t", "isgd_conf_t", "isg_plugin_input_t"):
            yield worker, state, "dir", "", "add_name remove_name write"
            yield worker, state, "file", "", "append create setattr unlink write"
        for endpoint in (SOCKET, "isgd_socket_t", "isg_plugin_socket_t", "isg_sim_runtime_t"):
            yield worker, endpoint, "sock_file", "", "create unlink write"
    for subject in ("user_t", "isg_plugin_t", "isg_sim_t"):
        yield subject, SOCKET, "sock_file", "", "create unlink write"
    for target in ("var_run_t", "isgd_runtime_t", PARENT, "isg_sim_runtime_t",
                   "system_dbusd_var_run_t", "udev_var_run_t", "tmpfs_t"):
        yield MANAGER, target, "dir", "mounton", ""


def check_live(rules):
    if Path("/sys/fs/selinux/enforce").read_bytes().strip() != b"1":
        raise ValueError("the installed kernel must be enforcing")
    lib = provider["kernel_policy"]()
    for path, label, kind, mode in (
        ("/usr/libexec/isg/isg-compute-worker", EXEC, stat.S_ISREG, None),
        ("/usr/lib/systemd/system/isg-compute@.service", UNIT, stat.S_ISREG, None),
        ("/run/isg-compute", PARENT, stat.S_ISDIR, 0o700),
        ("/run/isg-compute/worker.sock", SOCKET, stat.S_ISSOCK, 0o600),
    ):
        info = os.lstat(path)
        if not kind(info.st_mode) or info.st_uid != 0 or info.st_gid != 0:
            raise ValueError("unexpected kind or owner on " + path)
        if mode is not None and stat.S_IMODE(info.st_mode) != mode:
            raise ValueError("unexpected mode on " + path)
        value = provider["file_context"](lib, path, follow=False)
        if provider["context_type"](value) != label:
            raise ValueError("unexpected label on {}: {!r}".format(path, value))

    lib.security_compute_create_name_raw.argtypes = [
        ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint16, ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_char_p),
    ]
    lib.security_compute_create_name_raw.restype = ctypes.c_int
    for src, target, kind, name, expected in TRANSITIONS:
        result = ctypes.c_char_p()
        cls = lib.string_to_security_class(kind.encode("ascii"))
        if lib.security_compute_create_name_raw(
            context(src).encode("ascii"), context(target).encode("ascii"), cls,
            None if name is None else name.encode("ascii"), ctypes.byref(result),
        ) < 0:
            raise OSError(ctypes.get_errno(), os.strerror(ctypes.get_errno()))
        try:
            if provider["context_type"](result.value) != expected:
                raise ValueError("wrong {} transition for {}: {!r}".format(kind, src, result.value))
        finally:
            lib.freecon(result)
    for source, target, kind, allowed, denied in rules:
        provider["check_access"](lib, context(source).encode("ascii"), context(target).encode("ascii"),
                                 kind, allowed, denied)


def check_offline(path, rules):
    # checkpolicy's native security server computes complete access vectors,
    # including enabled conditionals and constraints, from this linked binary.
    def debug(commands):
        proc = subprocess.run(["checkpolicy", "-M", "-b", "-d", str(path)],
                              input="\n".join(commands + ["q", ""]), universal_newlines=True,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              env=dict(os.environ, LC_ALL="C"), timeout=120, check=True)
        return proc.stdout

    contexts = sorted({context(label) for row in rules for label in row[:2]})
    register = [line for ctx in contexts for line in ("2", ctx)]
    ids = re.findall(r"^sid (\d+)$", debug(register), flags=re.MULTILINE)
    if len(ids) != len(contexts):
        raise ValueError("checkpolicy could not resolve every test context")
    sids = dict(zip(contexts, ids))
    requests = []
    for source, target, kind, _, _ in rules:
        requests.extend(("0", sids[context(source)], sids[context(target)], kind))
    output = debug(register + requests)
    if re.findall(r"^sid (\d+)$", output, flags=re.MULTILINE) != ids:
        raise ValueError("checkpolicy returned inconsistent context IDs")
    vectors = re.findall(r"^allowed \{([^}]*)\}$", output, flags=re.MULTILINE)
    if len(vectors) != len(rules):
        raise ValueError("checkpolicy did not resolve every requested access vector")

    import setools
    binary = setools.SELinuxPolicy(str(path))
    for domain in (BROKER, HARDWARE, SIMULATOR):
        if binary.lookup_type(domain).ispermissive:
            raise ValueError("permissive source domain " + domain)
    failures = []
    for rule, vector in zip(rules, vectors):
        src, target, kind, allowed, denied = rule
        effective = set(vector.split())
        if set(allowed.split()) - effective or set(denied.split()) & effective:
            failures.append("{} -> {}:{} missing={} unexpectedly allowed={}".format(
                src, target, kind, sorted(set(allowed.split()) - effective),
                sorted(set(denied.split()) & effective)))
    if failures:
        raise ValueError("\n".join(failures))
    # A single pass keeps this check usable on emulated EL build guests.
    missing = set(TRANSITIONS)
    endpoints = {(src, target) for src, target, _, _, _ in TRANSITIONS}
    gpu_sources = {HARDWARE} | {str(a) for a in binary.lookup_type(HARDWARE).attributes()}
    gpu_targets = {"dri_device_t"} | {str(a) for a in binary.lookup_type("dri_device_t").attributes()}
    ioctls = set()
    query = setools.TERuleQuery(binary, ruletype=["allowxperm", "type_transition"])
    for rule in query.results():
        src, target = str(rule.source), str(rule.target)
        if rule.extended:
            if src in gpu_sources and target in gpu_targets and str(rule.tclass) == "chr_file":
                ioctls.update(rule.perms)
        elif (src, target) in endpoints:
            try:
                name = rule.filename
            except setools.exception.TERuleNoFilename:
                name = None
            missing.discard((src, target, str(rule.tclass), name, str(rule.default)))
    if missing:
        raise ValueError("missing type transitions: {!r}".format(missing))
    if ioctls != set(range(0x6400, 0x6500)):
        raise ValueError("unexpected DRM ioctl range in the linked worker policy")


def check_file_contexts(database):
    import selinux
    option = selinux.selinux_opt()
    option.type = selinux.SELABEL_OPT_PATH
    option.value = str(database)
    handle = selinux.selabel_open(selinux.SELABEL_CTX_FILE, option, 1)
    try:
        def lookup(path, kind):
            rc, value = selinux.selabel_lookup_raw(handle, path, kind)
            if rc < 0:
                raise ValueError("file context missing for " + path)
            return provider["context_type"](value.encode("ascii"))

        for path, kind, expected in (
            ("/usr/libexec/isg/isg-compute-worker", stat.S_IFREG, EXEC),
            ("/usr/lib/systemd/system/isg-compute@.service", stat.S_IFREG, UNIT),
            ("/run/isg-compute", stat.S_IFDIR, PARENT),
            ("/run/isg-compute/worker.sock", stat.S_IFSOCK, SOCKET),
            ("/var/run/isg-compute", stat.S_IFDIR, PARENT),
            ("/var/run/isg-compute/worker.sock", stat.S_IFSOCK, SOCKET),
            ("/dev/dri/renderD128", stat.S_IFCHR, "dri_device_t"),
        ):
            actual = lookup(path, kind)
            if actual != expected:
                raise ValueError("{} resolves to {}, expected {}".format(path, actual, expected))
        for path, kind, reserved in (
            ("/etc/systemd/system/isg-compute@override.service", stat.S_IFREG, UNIT),
            ("/usr/lib/systemd/system/isg-compute@other.service", stat.S_IFREG, UNIT),
            ("/run/isg-compute/other.sock", stat.S_IFSOCK, SOCKET),
            ("/usr/libexec/isg/other-worker", stat.S_IFREG, EXEC),
        ):
            if lookup(path, kind) == reserved:
                raise ValueError("reserved package label on " + path)
        print("File contexts verified; primary DRM uses {}, render uses dri_device_t".format(
            lookup("/dev/dri/card0", stat.S_IFCHR)))
        return lookup("/dev/kfd", stat.S_IFCHR)
    finally:
        selinux.selabel_close(handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--policy", type=Path, help="read an offline linked binary with checkpolicy and SETools")
    parser.add_argument("--file-contexts", type=Path, help="check path labels in an offline file_contexts database")
    args = parser.parse_args()
    rules = list(decisions())
    # The distribution may provide a dedicated HSA type. Query the database
    # by kind so this also runs on a machine without the device.
    if args.file_contexts:
        if not args.policy:
            parser.error("--file-contexts requires --policy")
        hsa = check_file_contexts(args.file_contexts)
    else:
        raw = subprocess.check_output(["matchpathcon", "-n", "-m", "chr_file", "/dev/kfd"])
        hsa = provider["context_type"](raw.strip())
    for worker in (HARDWARE, SIMULATOR):
        rules.append((worker, hsa, "chr_file", "", "ioctl map open read write"))
    if args.policy:
        check_offline(args.policy, rules)
    else:
        check_live(rules)
    print("Verified {} compute access vectors and {} transitions ({})".format(
        len(rules), len(TRANSITIONS), args.policy or "installed enforcing kernel"))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        sys.exit("Compute policy check: {}".format(exc))
