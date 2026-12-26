#!/usr/bin/env python3
"""Static regression checker for ISG compute systemd unit and drop-in files."""

import argparse
import re
import shlex
import sys
from pathlib import Path


REQUIRED_INACCESSIBLE = (
    "-/run/isg",
    "-/run/isg-compute",
    "-/run/isg-sim",
    "-/run/dbus",
)
REQUIRED_ENV = (
    "XDG_CACHE_HOME=/tmp",
    "MESA_SHADER_CACHE_DISABLE=true",
    "__GL_SHADER_DISK_CACHE=0",
)
REQUIRED_DENIED_SYSCALL_GROUPS = (
    "@mount",
    "@module",
    "@raw-io",
    "@reboot",
    "@swap",
    "@debug",
)
FORBIDDEN_READDED_SYSCALLS = frozenset((
    "@debug",
    "@mount",
    "@module",
    "@raw-io",
    "@reboot",
    "@swap",
    "ptrace",
    "process_vm_readv",
    "process_vm_writev",
    "perf_event_open",
    "lookup_dcookie",
))
EXPECTED_RENDER_NODES = frozenset(
    "/dev/dri/renderD{}".format(n) for n in range(128, 192)
)
EXPECTED_BIND_PATHS = frozenset("-" + node for node in EXPECTED_RENDER_NODES)
EXPECTED_DEVICE_ALLOW = frozenset(node + " rw" for node in EXPECTED_RENDER_NODES)
FORBIDDEN_DEVICE_FRAGMENTS = (
    "nvidiactl",
    "nvidia",
    "/dev/dri/card",
    "card",
    "/dev/kfd",
    "kfd",
    "/dev/mem",
    "/dev/port",
    "char-nvidia",
)
SIZE_SUFFIXES = {
    "": 1,
    "B": 1,
    "K": 1024,
    "M": 1024 ** 2,
    "G": 1024 ** 3,
    "T": 1024 ** 4,
}


def read_logical_lines(path):
    """Read systemd unit lines, handling comments and backslash continuations."""
    raw_lines = path.read_text(encoding="utf-8").splitlines()
    logical = []
    buf = ""
    start_line = None
    for lineno, raw in enumerate(raw_lines, 1):
        stripped = raw.strip()
        if not buf:
            if not stripped or stripped.startswith("#") or stripped.startswith(";"):
                continue
            start_line = lineno
        else:
            if stripped.startswith("#") or stripped.startswith(";"):
                continue
        if raw.endswith("\\"):
            buf += raw[:-1] + " "
        else:
            buf += raw
            logical.append((start_line, buf.strip()))
            buf = ""
            start_line = None
    if buf:
        logical.append((start_line, buf.strip()))
    return logical


def parse_unit(path):
    """Parse a systemd unit/drop-in file preserving section and directive order."""
    sections = {}
    section_order = []
    current = None
    for lineno, line in read_logical_lines(path):
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1].strip()
            if not current:
                raise ValueError("{}:{}: empty section header".format(path, lineno))
            if current not in sections:
                sections[current] = {}
                section_order.append(current)
            continue
        if current is None:
            raise ValueError("{}:{}: directive outside any section".format(path, lineno))
        if "=" not in line:
            raise ValueError("{}:{}: malformed directive {!r}".format(path, lineno, line))
        key, value = line.split("=", 1)
        key = key.strip()
        value = value.strip()
        if not key:
            raise ValueError("{}:{}: empty directive key".format(path, lineno))
        sections[current].setdefault(key, []).append((lineno, value))
    return section_order, sections


def last_scalar(section, key):
    entries = section.get(key)
    if not entries:
        return None
    return entries[-1][1]


def effective_entries(section, key):
    """Apply systemd list-reset semantics (empty value clears previous entries)."""
    result = []
    for _, value in section.get(key, []):
        if value == "":
            result = []
        else:
            result.append(value)
    return result


def effective_tokens(section, key):
    tokens = []
    for entry in effective_entries(section, key):
        tokens.extend(shlex.split(entry))
    return tokens


def strip_mount_prefix(token):
    idx = 0
    while idx < len(token) and token[idx] in "-+":
        idx += 1
    path_part = token[idx:]
    if ":" in path_part:
        path_part = path_part.split(":", 1)[0]
    return path_part


def parse_memory_bytes(value, name):
    match = re.fullmatch(r"([0-9]+)\s*([KMGTB]?)", value)
    if not match:
        raise ValueError("invalid {} value {!r}".format(name, value))
    return int(match.group(1)) * SIZE_SUFFIXES[match.group(2)]


def parse_quota_percent(value):
    match = re.fullmatch(r"([0-9]+(?:\.[0-9]+)?)%", value)
    if not match:
        raise ValueError("invalid CPUQuota value {!r}".format(value))
    return float(match.group(1))


def parse_limit_nofile(value):
    parts = value.split(":")
    if len(parts) not in (1, 2) or not all(p.isdigit() for p in parts):
        raise ValueError("invalid LimitNOFILE value {!r}".format(value))
    values = [int(p) for p in parts]
    if len(values) == 2 and values[0] > values[1]:
        raise ValueError("LimitNOFILE soft limit exceeds hard limit: {!r}".format(value))
    return values[0], values[-1]


def check_compute_service(path, check_quotas=False):
    if not path.is_file():
        raise ValueError("missing compute service unit: {}".format(path))
    _, sections = parse_unit(path)
    errors = []

    unit = sections.get("Unit")
    service = sections.get("Service")
    if unit is None:
        errors.append("missing [Unit] section")
        unit = {}
    if service is None:
        errors.append("missing [Service] section")
        service = {}

    if last_scalar(unit, "CollectMode") != "inactive-or-failed":
        errors.append("[Unit] CollectMode must be inactive-or-failed")
    if "isg-compute.socket" not in effective_tokens(unit, "BindsTo"):
        errors.append("[Unit] BindsTo must include isg-compute.socket")
    if "isg-compute.socket" not in effective_tokens(unit, "After"):
        errors.append("[Unit] After must include isg-compute.socket")

    required_scalars = (
        ("Type", "simple"),
        ("User", "isg-compute"),
        ("Group", "isg-compute"),
        ("SELinuxContext", "system_u:system_r:isg_compute_t:s0"),
        ("ExecStart", "/usr/libexec/isg/isg-compute-worker --systemd-socket"),
        ("Restart", "no"),
        ("KillMode", "control-group"),
        ("SendSIGKILL", "yes"),
        ("LimitCORE", "0"),
        ("MemoryAccounting", "yes"),
        ("TasksAccounting", "yes"),
        ("CPUAccounting", "yes"),
        ("NoNewPrivileges", "yes"),
        ("PrivateTmp", "yes"),
        ("PrivateNetwork", "yes"),
        ("ProtectSystem", "strict"),
        ("ProtectHome", "yes"),
        ("ProtectKernelModules", "yes"),
        ("ProtectKernelTunables", "yes"),
        ("ProtectControlGroups", "yes"),
        ("RestrictNamespaces", "yes"),
        ("RestrictRealtime", "yes"),
        ("RestrictSUIDSGID", "yes"),
        ("LockPersonality", "yes"),
        ("MemoryDenyWriteExecute", "yes"),
        ("SystemCallArchitectures", "native"),
        ("SystemCallErrorNumber", "ENOSYS"),
        ("PrivateDevices", "yes"),
        ("DevicePolicy", "closed"),
    )
    for key, expected in required_scalars:
        actual = last_scalar(service, key)
        if actual != expected:
            errors.append("[Service] {} must be {!r} (got {!r})".format(key, expected, actual))

    ro_paths = effective_tokens(service, "ReadOnlyPaths")
    if "/sys" not in ro_paths:
        errors.append("[Service] ReadOnlyPaths must include '/sys' (got {!r})".format(ro_paths))

    for cap_key in ("CapabilityBoundingSet", "AmbientCapabilities"):
        if cap_key not in service:
            errors.append("[Service] {} must be explicitly cleared".format(cap_key))
        elif effective_tokens(service, cap_key):
            errors.append("[Service] {} must be empty (got {!r})".format(
                cap_key, effective_tokens(service, cap_key)))

    af_tokens = effective_tokens(service, "RestrictAddressFamilies")
    if af_tokens != ["AF_UNIX"]:
        errors.append("[Service] RestrictAddressFamilies must be strictly AF_UNIX (got {!r})".format(af_tokens))

    supp_groups = effective_tokens(service, "SupplementaryGroups")
    if supp_groups != ["render"]:
        errors.append("[Service] SupplementaryGroups must be strictly ['render'] (got {!r})".format(supp_groups))

    env_tokens = set(effective_tokens(service, "Environment"))
    for item in REQUIRED_ENV:
        if item not in env_tokens:
            errors.append("[Service] Environment missing {!r}".format(item))

    tmpfs_tokens = effective_tokens(service, "TemporaryFileSystem")
    has_run_ro = False
    for token in tmpfs_tokens:
        if ":" in token:
            mount_path, opts_raw = token.split(":", 1)
            opts = [opt.strip() for opt in opts_raw.split(",") if opt.strip()]
        else:
            mount_path, opts = token, []
        if mount_path == "/run":
            if "rw" in opts or "ro" not in opts:
                errors.append("[Service] TemporaryFileSystem for /run must be read-only (:ro), got {!r}".format(token))
            else:
                has_run_ro = True
    if not has_run_ro:
        errors.append("[Service] TemporaryFileSystem must contain '/run:ro'")

    bind_ro = effective_tokens(service, "BindReadOnlyPaths")
    if "-/run/udev/data" not in bind_ro:
        errors.append("[Service] BindReadOnlyPaths must contain '-/run/udev/data'")
    for token in bind_ro:
        target = strip_mount_prefix(token)
        if (target == "/run" or target.startswith("/run/")) and token != "-/run/udev/data":
            errors.append("[Service] unexpected /run BindReadOnlyPaths entry {!r}".format(token))

    inaccessible_raw = service.get("InaccessiblePaths", [])
    if not inaccessible_raw:
        errors.append("[Service] missing InaccessiblePaths directive")
    else:
        if inaccessible_raw[-1][1] == "":
            errors.append("[Service] trailing empty InaccessiblePaths= reset line is forbidden")
        inaccessible_tokens = set(effective_tokens(service, "InaccessiblePaths"))
        for required_path in REQUIRED_INACCESSIBLE:
            if required_path not in inaccessible_tokens:
                bare = required_path[1:]
                if bare in inaccessible_tokens:
                    errors.append(
                        "[Service] InaccessiblePaths entry {!r} must use leading '-' prefix ({!r})".format(
                            bare, required_path))
                else:
                    errors.append("[Service] InaccessiblePaths missing {!r}".format(required_path))

    bind_paths = effective_tokens(service, "BindPaths")
    for token in bind_paths:
        lower = token.lower()
        for bad in FORBIDDEN_DEVICE_FRAGMENTS:
            if bad in lower:
                errors.append("[Service] forbidden BindPaths entry {!r}".format(token))
                break
    bind_set = set(bind_paths)
    if bind_set != EXPECTED_BIND_PATHS or len(bind_paths) != len(EXPECTED_BIND_PATHS):
        extra = sorted(bind_set - EXPECTED_BIND_PATHS)
        missing = sorted(EXPECTED_BIND_PATHS - bind_set)
        errors.append(
            "[Service] BindPaths must match exact -/dev/dri/renderD128..191 set "
            "(extra={}, missing={}, count={})".format(extra[:5], missing[:5], len(bind_paths)))

    device_allows = effective_entries(service, "DeviceAllow")
    normalized_allows = []
    for entry in device_allows:
        parts = entry.split()
        lower = entry.lower()
        for bad in FORBIDDEN_DEVICE_FRAGMENTS:
            if bad in lower:
                errors.append("[Service] forbidden DeviceAllow entry {!r}".format(entry))
                break
        if len(parts) != 2 or parts[1] != "rw" or parts[0] not in EXPECTED_RENDER_NODES:
            errors.append("[Service] unexpected DeviceAllow entry {!r}".format(entry))
        else:
            normalized_allows.append("{} {}".format(parts[0], parts[1]))
    allow_set = set(normalized_allows)
    if allow_set != EXPECTED_DEVICE_ALLOW or len(normalized_allows) != len(EXPECTED_DEVICE_ALLOW):
        extra = sorted(allow_set - EXPECTED_DEVICE_ALLOW)
        missing = sorted(EXPECTED_DEVICE_ALLOW - allow_set)
        errors.append(
            "[Service] DeviceAllow must match exact /dev/dri/renderD128..191 rw set "
            "(extra={}, missing={}, count={})".format(extra[:5], missing[:5], len(normalized_allows)))

    scf_entries = effective_entries(service, "SystemCallFilter")
    if not scf_entries:
        errors.append("[Service] SystemCallFilter must be non-empty")
    else:
        first_entry = scf_entries[0]
        if first_entry.startswith("~"):
            errors.append("[Service] first SystemCallFilter entry must be an allowlist (@system-service)")
        elif "@system-service" not in first_entry.split():
            errors.append("[Service] first SystemCallFilter entry must include @system-service")

        denied_groups = set()
        last_debug_deny_idx = None
        kcmp_allow_indices = []
        for idx, entry in enumerate(scf_entries):
            if entry.startswith("~"):
                tokens = entry[1:].split()
                denied_groups.update(tokens)
                if "@debug" in tokens:
                    last_debug_deny_idx = idx
            else:
                tokens = entry.split()
                if "kcmp" in tokens:
                    kcmp_allow_indices.append(idx)
                if last_debug_deny_idx is not None:
                    readded = sorted(FORBIDDEN_READDED_SYSCALLS.intersection(tokens))
                    if readded:
                        errors.append(
                            "[Service] SystemCallFilter re-adds forbidden syscalls after ~@debug: {!r}".format(
                                readded))
        missing_denied = [g for g in REQUIRED_DENIED_SYSCALL_GROUPS if g not in denied_groups]
        if missing_denied:
            errors.append("[Service] SystemCallFilter missing denied groups: {!r}".format(missing_denied))
        if last_debug_deny_idx is None:
            errors.append("[Service] SystemCallFilter must deny ~@debug")
        else:
            for kcmp_idx in kcmp_allow_indices:
                if kcmp_idx <= last_debug_deny_idx:
                    errors.append(
                        "[Service] SystemCallFilter=kcmp must appear strictly after ~@debug")

    if check_quotas:
        mem_high = last_scalar(service, "MemoryHigh")
        mem_max = last_scalar(service, "MemoryMax")
        mem_swap = last_scalar(service, "MemorySwapMax")
        tasks_max = last_scalar(service, "TasksMax")
        cpu_quota = last_scalar(service, "CPUQuota")
        limit_nofile = last_scalar(service, "LimitNOFILE")
        if not mem_high or not mem_max:
            errors.append("[Service] quota check requires MemoryHigh and MemoryMax")
        else:
            try:
                high_b = parse_memory_bytes(mem_high, "MemoryHigh")
                max_b = parse_memory_bytes(mem_max, "MemoryMax")
                if max_b >= 4 * (1024 ** 3):
                    errors.append("[Service] MemoryMax must be < 4G (got {!r})".format(mem_max))
                if high_b > max_b:
                    errors.append("[Service] MemoryHigh must not exceed MemoryMax")
            except ValueError as exc:
                errors.append("[Service] {}".format(exc))
        if mem_swap != "0":
            errors.append("[Service] MemorySwapMax must be '0' (got {!r})".format(mem_swap))
        if not tasks_max or not tasks_max.isdigit() or not (1 <= int(tasks_max) <= 256):
            errors.append("[Service] TasksMax must be in 1..=256 (got {!r})".format(tasks_max))
        if not cpu_quota:
            errors.append("[Service] CPUQuota must be set")
        else:
            try:
                if parse_quota_percent(cpu_quota) < 100.0:
                    errors.append("[Service] CPUQuota must be >= 100% (got {!r})".format(cpu_quota))
            except ValueError as exc:
                errors.append("[Service] {}".format(exc))
        if not limit_nofile:
            errors.append("[Service] LimitNOFILE must be set")
        else:
            try:
                soft_nf, _ = parse_limit_nofile(limit_nofile)
                if soft_nf < 512:
                    errors.append("[Service] LimitNOFILE must be >= 512 (got {!r})".format(limit_nofile))
            except ValueError as exc:
                errors.append("[Service] {}".format(exc))

    if errors:
        raise ValueError("{}: {}".format(path.name, "; ".join(errors)))


def check_compute_socket(path):
    if not path.is_file():
        raise ValueError("missing compute socket unit: {}".format(path))
    _, sections = parse_unit(path)
    errors = []

    unit = sections.get("Unit")
    sock = sections.get("Socket")
    if unit is None:
        errors.append("missing [Unit] section")
        unit = {}
    if sock is None:
        errors.append("missing [Socket] section")
        sock = {}

    if "isgd.service" not in effective_tokens(unit, "PartOf"):
        errors.append("[Unit] PartOf must include isgd.service")

    required_scalars = (
        ("ListenStream", "/run/isg-compute/worker.sock"),
        ("Accept", "yes"),
        ("SocketUser", "root"),
        ("SocketGroup", "root"),
        ("SocketMode", "0600"),
        ("DirectoryMode", "0700"),
        ("RemoveOnStop", "yes"),
    )
    for key, expected in required_scalars:
        actual = last_scalar(sock, key)
        if actual != expected:
            errors.append("[Socket] {} must be {!r} (got {!r})".format(key, expected, actual))

    if errors:
        raise ValueError("{}: {}".format(path.name, "; ".join(errors)))


def check_video_dropin(path):
    if not path.is_file():
        raise ValueError("missing video group drop-in: {}".format(path))
    section_order, sections = parse_unit(path)
    errors = []

    if section_order != ["Service"]:
        errors.append("must contain ONLY [Service] section (got {!r})".format(section_order))
    service = sections.get("Service", {})
    unexpected_keys = sorted(k for k in service if k != "SupplementaryGroups")
    if unexpected_keys:
        errors.append("forbidden directives in video drop-in: {!r}".format(unexpected_keys))

    assignments = service.get("SupplementaryGroups", [])
    if not assignments:
        errors.append("missing SupplementaryGroups=video directive")
    else:
        for lineno, value in assignments:
            if value == "":
                errors.append("line {}: empty SupplementaryGroups= reset is forbidden".format(lineno))
        tokens = effective_tokens(service, "SupplementaryGroups")
        if tokens != ["video"]:
            errors.append("SupplementaryGroups must be strictly ['video'] (got {!r})".format(tokens))

    if errors:
        raise ValueError("{}: {}".format(path.name, "; ".join(errors)))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "systemd_dir",
        type=Path,
        help="directory containing isg-compute@.service and isg-compute.socket",
    )
    parser.add_argument(
        "--video-dropin",
        type=Path,
        default=None,
        help="optional path to compute-video-group.conf opt-in drop-in template",
    )
    parser.add_argument(
        "--check-quotas",
        action="store_true",
        help="also verify Stage-3 worker cgroup resource quota bounds",
    )
    args = parser.parse_args(argv)

    systemd_dir = args.systemd_dir
    if not systemd_dir.is_dir():
        sys.exit("Systemd units: directory not found: {}".format(systemd_dir))

    try:
        check_compute_service(systemd_dir / "isg-compute@.service", check_quotas=args.check_quotas)
        check_compute_socket(systemd_dir / "isg-compute.socket")
        if args.video_dropin is not None:
            check_video_dropin(args.video_dropin)
    except (OSError, ValueError) as exc:
        sys.exit("Systemd units: {}".format(exc))

    checked = ["isg-compute@.service", "isg-compute.socket"]
    if args.video_dropin is not None:
        checked.append(args.video_dropin.name)
    print("Systemd unit static checks passed ({})".format(", ".join(checked)))


if __name__ == "__main__":
    main()
