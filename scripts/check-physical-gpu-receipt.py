#!/usr/bin/env python3
"""Schema and privacy leak validator for physical-gpu-receipt.v1 JSON receipts.

Compatible with stdlib-only Python 3.6.8+ (Rocky Linux 8 / EL8 baseline).
"""

import argparse
from datetime import datetime
import ipaddress
import json
import math
from pathlib import Path
import re
import socket
import sys


SCHEMA_VERSION = "physical-gpu-receipt.v1"

VALID_BASELINE_POLICIES = frozenset((
    "stock-v0.4.0-baseline",
    "post-v0.4.0-remediated",
))

VALID_PACKAGE_KINDS = frozenset(("rpm", "deb"))

VALID_OPERATOR_ROLES = frozenset(("read_only", "isg_admin", "root"))

VALID_SELINUX_MODES = frozenset((
    "Enforcing",
    "Permissive",
    "Disabled",
    "Unavailable",
))

VALID_VENDORS = frozenset(("nvidia", "amd"))

EXPECTED_PCI_VENDOR_PREFIX = {
    "nvidia": "10de",
    "amd": "1002",
}

NVIDIA_MODULE_FLAVORS = frozenset((
    "nvidia-open",
    "nvidia-proprietary",
    "nouveau",
))

AMD_MODULE_FLAVORS = frozenset((
    "amdgpu-in-tree",
    "amdgpu-dkms",
))

VALID_MODULE_FLAVORS = NVIDIA_MODULE_FLAVORS | AMD_MODULE_FLAVORS

PHASES = (
    "read_only_telemetry",
    "drm_display",
    "tuning_read",
    "write_rejection_check",
    "vulkan_vram_stress",
    "vulkan_interconnect_stress",
    "stress_cancel",
    "nv_accept_hardware",
)
PHASE_SET = frozenset(PHASES)

VALID_STATUS = frozenset(("pass", "fail", "blocked", "not_run"))

VALID_BACKENDS = frozenset((
    None,
    "vulkan_hardware",
    "vulkan_software",
    "simulator",
))

VALID_TIME_BASIS = frozenset((
    None,
    "device_timestamp",
    "host_round_trip",
))

VALID_TERM = frozenset((
    None,
    "completed",
    "cancelled",
    "timed_out",
    "gpu_hang",
    "device_lost",
    "driver_reset",
    "out_of_memory",
    "data_mismatch",
    "worker_exit",
    "protocol_error",
    "unsupported",
    "insufficient_work",
))

VALID_UNEXEC_REASONS = frozenset((
    "not_applicable_vendor",
    "awaiting_owner_authorization",
    "blocked_by_v040_baseline",
    "hardware_not_present",
    "out_of_scope_baseline",
    "not_run_other",
))

REDACTION_FLAGS = (
    "no_hostnames_or_lab_names",
    "no_serials_or_uuids",
    "no_ip_mac_or_private_paths",
    "raw_evidence_retained_locally_only",
)

NOT_RUN_NULL_METRIC_FIELDS = (
    "backend",
    "expected_min_work",
    "vram_gib_s",
    "interconnect_gb_s",
    "completed_work",
    "data_errors",
    "termination_reason",
    "passed",
    "measurement_bytes",
    "measurement_elapsed_ns",
    "measurement_time_basis",
)

WORKER_INT_FIELDS = (
    "vm_hwm_kib",
    "vm_rss_kib",
    "threads",
)

MAX_NESTING_DEPTH = 64

GENERIC_SHORT_HOSTNAMES = frozenset((
    "localhost",
    "amd",
    "nvidia",
    "gpu",
    "dev",
    "log",
    "run",
    "rpm",
    "deb",
    "linux",
    "ubuntu",
    "rocky",
    "rhel",
    "mesa",
    "vulkan",
    "root",
    "admin",
    "pass",
    "fail",
    "null",
    "true",
    "false",
    "ok",
))

SEMVER_RE = re.compile(
    r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?"
)
HEX40_RE = re.compile(r"[0-9a-f]{40}")
HEX64_RE = re.compile(r"[0-9a-f]{64}")
PCI_VD_RE = re.compile(r"[0-9a-f]{4}:[0-9a-f]{4}")
RENDER_MODE_RE = re.compile(r"[a-zA-Z0-9_.-]+:[a-zA-Z0-9_.-]+ 0[0-7]{3}")
PPFEATUREMASK_RE = re.compile(r"0x[0-9a-fA-F]+")
JST_ISO_RE = re.compile(
    r"([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})(?:\.([0-9]{1,9}))?\+09:00"
)

PII_PATTERNS = (
    ("gpu_uuid", re.compile(r"(?<![A-Za-z0-9-])GPU-[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-")),
    (
        "uuid",
        re.compile(
            r"(?<!GPU-)(?<![A-Za-z0-9-])[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-"
            r"[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}(?![A-Za-z0-9-])"
        ),
    ),
    (
        "pci_bdf",
        re.compile(
            r"(?<![0-9a-fA-F:])[0-9a-fA-F]{4,8}:[0-9a-fA-F]{2}:[0-9a-fA-F]{2}\.[0-7](?![0-9a-fA-F.])"
        ),
    ),
    (
        "mac",
        re.compile(
            r"(?<![0-9a-fA-F:])(?:[0-9a-fA-F]{2}:){5}[0-9a-fA-F]{2}(?![0-9a-fA-F:])"
        ),
    ),
    (
        "private_path",
        re.compile(
            r"/(?:home|root|users)(?![A-Za-z0-9_-])|(?<![A-Za-z0-9_])[A-Za-z]:(?:\\|/)",
            re.IGNORECASE,
        ),
    ),
    (
        "audit_metadata",
        re.compile(r"\b(?:node|hostname|addr|terminal|auid)=\S+"),
    ),
)

IPV4_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?<![0-9]\.)"
    r"(?:(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])\.){3}"
    r"(?:25[0-5]|2[0-4][0-9]|1?[0-9]?[0-9])"
    r"(?![A-Za-z0-9_]|\.[0-9])"
)

KERNEL_4PART_RE = re.compile(
    r"[3-9]\.[0-9]{1,2}\.[0-9]{1,3}\.[0-9]{1,3}-"
    r"(?:generic|lowlatency|lts|server|cloud|hwe|oem|rt|default|x86_64|amd64)"
    r"(?![A-Za-z0-9_])"
)

VULKAN_PREFIX_RE = re.compile(r"(?:^|\s)Vulkan\s+$", re.IGNORECASE)

IPV6_SPAN_RE = re.compile(
    r"(?<![0-9a-zA-Z])[0-9a-fA-F:.]+(?:%[A-Za-z0-9_.-]+)?(?![0-9a-zA-Z])"
)

_AUTO_LOCAL_HOSTNAME = object()


def _in_str_set(value, valid):
    return isinstance(value, str) and value in valid


def _in_opt_str_set(value, valid):
    return value is None or (isinstance(value, str) and value in valid)


def _is_strict_int(value):
    return type(value) is int


def _is_strict_number(value):
    return type(value) in (int, float) and math.isfinite(value)


def _is_non_empty_str(value):
    return isinstance(value, str) and bool(value.strip())


def _parse_jst_timestamp(value):
    """Parse an ISO-8601 +09:00 timestamp using Python 3.6-safe calendar validation."""
    if not isinstance(value, str):
        return None
    match = JST_ISO_RE.fullmatch(value)
    if not match:
        return None
    year, month, day, hour, minute, second = (int(match.group(i)) for i in range(1, 7))
    frac = match.group(7) or ""
    microsecond = int((frac + "000000")[:6])
    try:
        return datetime(year, month, day, hour, minute, second, microsecond)
    except ValueError:
        return None


def _scan_tree(doc):
    """Iteratively walk parsed JSON tree, collecting strings and checking depth / finite floats."""
    strings = []
    non_finite_found = False
    depth_exceeded = False
    stack = [(doc, 0)]
    while stack:
        node, depth = stack.pop()
        if depth > MAX_NESTING_DEPTH:
            depth_exceeded = True
            continue
        if isinstance(node, str):
            strings.append(node)
        elif isinstance(node, float):
            if not math.isfinite(node):
                non_finite_found = True
        elif isinstance(node, dict):
            for key, val in node.items():
                if isinstance(key, str):
                    strings.append(key)
                stack.append((val, depth + 1))
        elif isinstance(node, list):
            for elem in node:
                stack.append((elem, depth + 1))
    return strings, non_finite_found, depth_exceeded


def _contains_ipv4(text):
    for match in IPV4_RE.finditer(text):
        start = match.start()
        if KERNEL_4PART_RE.match(text, start):
            continue
        if match.group(0).startswith("1."):
            prefix = text[max(0, start - 16):start]
            if VULKAN_PREFIX_RE.search(prefix):
                continue
        return True
    return False


def _contains_ipv6(text):
    for match in IPV6_SPAN_RE.finditer(text):
        candidate = match.group(0)
        if "%" in candidate:
            candidate = candidate.split("%", 1)[0]
        candidate = candidate.rstrip(".")
        if candidate.endswith(":") and not candidate.endswith("::"):
            candidate = candidate[:-1]
        if candidate.startswith(":") and not candidate.startswith("::"):
            candidate = candidate[1:]
        if candidate.count(":") < 2 or len(candidate) < 3:
            continue
        try:
            ipaddress.IPv6Address(candidate)
            return True
        except ValueError:
            continue
    return False


def _validate_provenance(prov, errors):
    if not isinstance(prov, dict):
        errors.append("provenance must be a JSON object")
        return None

    isg_ver = prov.get("isg_version")
    if not isinstance(isg_ver, str) or not SEMVER_RE.fullmatch(isg_ver):
        errors.append("provenance.isg_version must be a non-empty semver string")

    commit = prov.get("commit")
    if not isinstance(commit, str) or not HEX40_RE.fullmatch(commit):
        errors.append("provenance.commit must be 40 lowercase hex chars")

    core_sha = prov.get("core_pkg_sha256")
    if not isinstance(core_sha, str) or not HEX64_RE.fullmatch(core_sha):
        errors.append("provenance.core_pkg_sha256 must be 64 lowercase hex chars")

    gui_sha = prov.get("gui_pkg_sha256")
    if gui_sha is not None and (not isinstance(gui_sha, str) or not HEX64_RE.fullmatch(gui_sha)):
        errors.append("provenance.gui_pkg_sha256 must be null or 64 lowercase hex chars")

    if not _in_str_set(prov.get("package_kind"), VALID_PACKAGE_KINDS):
        errors.append("provenance.package_kind must be rpm or deb")

    if not _in_str_set(prov.get("operator_role"), VALID_OPERATOR_ROLES):
        errors.append("provenance.operator_role must be read_only, isg_admin, or root")

    if _parse_jst_timestamp(prov.get("timestamp_jst")) is None:
        errors.append("provenance.timestamp_jst must be a valid ISO-8601 +09:00 timestamp")

    for field in ("distro", "kernel", "systemd_version"):
        if not _is_non_empty_str(prov.get(field)):
            errors.append("provenance.{} must be a non-empty string".format(field))

    selinux_mode = prov.get("selinux_mode")
    if not _in_str_set(selinux_mode, VALID_SELINUX_MODES):
        errors.append(
            "provenance.selinux_mode must be Enforcing, Permissive, Disabled, or Unavailable"
        )
        return None
    return selinux_mode


def _validate_hardware_driver(hw, errors):
    if not isinstance(hw, dict):
        errors.append("hardware_driver must be a JSON object")
        return

    vendor = hw.get("vendor")
    if not _in_str_set(vendor, VALID_VENDORS):
        errors.append("hardware_driver.vendor must be nvidia or amd")

    for field in ("gpu_model", "driver_version"):
        if not _is_non_empty_str(hw.get(field)):
            errors.append("hardware_driver.{} must be a non-empty string".format(field))

    pci_vd = hw.get("pci_vendor_device")
    if not isinstance(pci_vd, str) or not PCI_VD_RE.fullmatch(pci_vd):
        errors.append("hardware_driver.pci_vendor_device must match xxxx:xxxx (lowercase hex)")
    elif _in_str_set(vendor, EXPECTED_PCI_VENDOR_PREFIX):
        expected_prefix = EXPECTED_PCI_VENDOR_PREFIX[vendor]
        if not pci_vd.startswith(expected_prefix + ":"):
            errors.append(
                "hardware_driver.pci_vendor_device {} does not match vendor {}".format(
                    pci_vd, vendor
                )
            )

    flavor = hw.get("kernel_module_flavor")
    if not _in_str_set(flavor, VALID_MODULE_FLAVORS):
        errors.append(
            "hardware_driver.kernel_module_flavor must be one of: {}".format(
                ", ".join(sorted(VALID_MODULE_FLAVORS))
            )
        )
    elif vendor == "nvidia" and flavor not in NVIDIA_MODULE_FLAVORS:
        errors.append(
            "hardware_driver.kernel_module_flavor {!r} is incompatible with vendor nvidia".format(
                flavor
            )
        )
    elif vendor == "amd" and flavor not in AMD_MODULE_FLAVORS:
        errors.append(
            "hardware_driver.kernel_module_flavor {!r} is incompatible with vendor amd".format(
                flavor
            )
        )

    icds = hw.get("vulkan_icds_present")
    if not isinstance(icds, list):
        errors.append("hardware_driver.vulkan_icds_present must be a list of ICD filenames")
    else:
        for idx, entry in enumerate(icds):
            if (
                not _is_non_empty_str(entry)
                or entry != entry.strip()
                or "/" in entry
                or "\\" in entry
                or ".." in entry
                or entry in (".", "..")
            ):
                errors.append(
                    "hardware_driver.vulkan_icds_present[{}] must be a basename-only filename".format(
                        idx
                    )
                )

    render_mode = hw.get("render_node_group_mode")
    if not isinstance(render_mode, str) or not RENDER_MODE_RE.fullmatch(render_mode):
        errors.append(
            "hardware_driver.render_node_group_mode must match '<owner>:<group> 0<octal>'"
        )

    ppmask = hw.get("ppfeaturemask")
    if vendor == "nvidia":
        if ppmask is not None:
            errors.append("hardware_driver.ppfeaturemask must be null for nvidia")
    elif ppmask is not None:
        if not isinstance(ppmask, str) or not PPFEATUREMASK_RE.fullmatch(ppmask):
            errors.append(
                "hardware_driver.ppfeaturemask must be null or hex string matching 0x[0-9a-fA-F]+"
            )

    for opt_bool in ("rebar_enabled", "display_attached"):
        if opt_bool in hw and hw[opt_bool] is not None and type(hw[opt_bool]) is not bool:
            errors.append("hardware_driver.{} must be a boolean or null".format(opt_bool))

    if "nvidia_drm_modeset" in hw and hw["nvidia_drm_modeset"] is not None:
        modeset = hw["nvidia_drm_modeset"]
        if vendor == "amd":
            errors.append("hardware_driver.nvidia_drm_modeset must be null for amd")
        elif not _in_str_set(modeset, ("Y", "N")):
            errors.append("hardware_driver.nvidia_drm_modeset must be 'Y', 'N', or null")


def _validate_unexecuted_items(unexec_raw, errors):
    if not isinstance(unexec_raw, list):
        errors.append("unexecuted_items must be a list")
        return set()

    unexec_items = set()
    for idx, entry in enumerate(unexec_raw):
        if not isinstance(entry, dict):
            errors.append("unexecuted_items[{}] must be a JSON object".format(idx))
            continue
        item = entry.get("item")
        if not _is_non_empty_str(item):
            errors.append("unexecuted_items[{}].item must be a non-empty string".format(idx))
        else:
            unexec_items.add(item)
        reason = entry.get("reason")
        if not _in_str_set(reason, VALID_UNEXEC_REASONS):
            errors.append(
                "unexecuted_items[{}].reason invalid: {!r}".format(idx, reason)
            )
        detail = entry.get("detail")
        if not _is_non_empty_str(detail):
            errors.append("unexecuted_items[{}].detail must be a non-empty string".format(idx))
    return unexec_items


def _validate_sub_runs(name, status, sub_runs, errors):
    if not isinstance(sub_runs, list):
        errors.append("{}: metrics.sub_runs must be a list".format(name))
        return
    if status == "not_run" and sub_runs:
        errors.append("{}: not_run phase must not have non-empty metrics.sub_runs".format(name))
        return
    for idx, sr in enumerate(sub_runs):
        prefix = "{}: metrics.sub_runs[{}]".format(name, idx)
        if not isinstance(sr, dict):
            errors.append("{} must be a JSON object".format(prefix))
            continue
        for int_field in ("expected_min_work", "completed_work", "data_errors"):
            val = sr.get(int_field)
            if val is not None and (not _is_strict_int(val) or val < 0):
                errors.append("{}.{} must be a non-negative int or null".format(prefix, int_field))
        for num_field in ("vram_gib_s", "interconnect_gb_s"):
            val = sr.get(num_field)
            if val is not None and (not _is_strict_number(val) or val < 0):
                errors.append("{}.{} must be a non-negative number or null".format(prefix, num_field))
        if not _in_opt_str_set(sr.get("termination_reason"), VALID_TERM):
            errors.append("{}.termination_reason is invalid".format(prefix))
        passed_val = sr.get("passed")
        if passed_val is not None and type(passed_val) is not bool:
            errors.append("{}.passed must be a boolean or null".format(prefix))
        if name == "vulkan_vram_stress" and sr.get("interconnect_gb_s") is not None:
            errors.append("{}: interconnect_gb_s must be null on vram workload".format(prefix))
        if name == "vulkan_interconnect_stress" and sr.get("vram_gib_s") is not None:
            errors.append("{}: vram_gib_s must be null on interconnect workload".format(prefix))


def _validate_phase(name, phase, selinux_mode, unexec_items, errors):
    if not isinstance(phase, dict):
        errors.append("{}: phase entry must be a JSON object".format(name))
        return

    status = phase.get("status")
    status_valid = _in_str_set(status, VALID_STATUS)
    if not status_valid:
        errors.append("{}: invalid status {!r}".format(name, status))

    simulated = phase.get("simulated")
    if status == "not_run":
        if name not in unexec_items:
            errors.append("{}: not_run phase must be listed in unexecuted_items".format(name))
        if simulated is not None:
            errors.append("{}: not_run phase must have simulated=null".format(name))
    elif status_valid:
        if simulated is not False:
            errors.append("{}: executed physical phase must have simulated=false".format(name))

    metrics = phase.get("metrics")
    if not isinstance(metrics, dict):
        errors.append("{}: metrics must be a JSON object".format(name))
        metrics_ok = False
    else:
        metrics_ok = True
        if not _in_opt_str_set(metrics.get("backend"), VALID_BACKENDS):
            errors.append("{}: invalid metrics.backend {!r}".format(name, metrics.get("backend")))
        if not _in_opt_str_set(metrics.get("termination_reason"), VALID_TERM):
            errors.append(
                "{}: invalid metrics.termination_reason {!r}".format(
                    name, metrics.get("termination_reason")
                )
            )
        if not _in_opt_str_set(metrics.get("measurement_time_basis"), VALID_TIME_BASIS):
            errors.append(
                "{}: invalid metrics.measurement_time_basis {!r}".format(
                    name, metrics.get("measurement_time_basis")
                )
            )

        for int_field in (
            "expected_min_work",
            "completed_work",
            "data_errors",
            "measurement_bytes",
            "measurement_elapsed_ns",
        ):
            val = metrics.get(int_field)
            if val is not None and (not _is_strict_int(val) or val < 0):
                errors.append(
                    "{}: metrics.{} must be a non-negative int or null".format(name, int_field)
                )

        for num_field in ("vram_gib_s", "interconnect_gb_s"):
            val = metrics.get(num_field)
            if val is not None and (not _is_strict_number(val) or val < 0):
                errors.append(
                    "{}: metrics.{} must be a non-negative number or null".format(name, num_field)
                )

        passed_val = metrics.get("passed")
        if passed_val is not None and type(passed_val) is not bool:
            errors.append("{}: metrics.passed must be a boolean or null".format(name))

        if status == "not_run":
            for field in NOT_RUN_NULL_METRIC_FIELDS:
                if metrics.get(field) is not None:
                    errors.append(
                        "{}: not_run phase must keep metrics.{} as null (no fabricated values)".format(
                            name, field
                        )
                    )
            extra = metrics.get("extra")
            if isinstance(extra, dict):
                for ek, ev in extra.items():
                    if type(ev) in (int, float):
                        errors.append(
                            "{}: not_run phase must keep metrics.extra.{} as null (no fabricated numeric values)".format(
                                name, ek
                            )
                        )

        if "sub_runs" in metrics and metrics["sub_runs"] is not None:
            _validate_sub_runs(name, status, metrics["sub_runs"], errors)

        if name == "vulkan_vram_stress" and metrics.get("interconnect_gb_s") is not None:
            errors.append("{}: interconnect_gb_s must be null on vram workload".format(name))
        if name == "vulkan_interconnect_stress" and metrics.get("vram_gib_s") is not None:
            errors.append("{}: vram_gib_s must be null on interconnect workload".format(name))

    wr = phase.get("worker_resources")
    if not isinstance(wr, dict):
        errors.append("{}: worker_resources must be a JSON object".format(name))
    else:
        for int_field in WORKER_INT_FIELDS:
            val = wr.get(int_field)
            if val is not None and (not _is_strict_int(val) or val < 0):
                errors.append(
                    "{}: worker_resources.{} must be a non-negative int or null".format(
                        name, int_field
                    )
                )
        exit_lat = wr.get("exit_latency_ms")
        if exit_lat is not None and (not _is_strict_number(exit_lat) or exit_lat < 0):
            errors.append(
                "{}: worker_resources.exit_latency_ms must be a non-negative number or null".format(
                    name
                )
            )
        if "cgroup_memory_peak_kib" in wr and wr["cgroup_memory_peak_kib"] is not None:
            cg_peak = wr["cgroup_memory_peak_kib"]
            if not _is_strict_int(cg_peak) or cg_peak < 0:
                errors.append(
                    "{}: worker_resources.cgroup_memory_peak_kib must be a non-negative int or null".format(
                        name
                    )
                )
        if status == "not_run":
            for wr_field in (
                "vm_hwm_kib",
                "vm_rss_kib",
                "threads",
                "exit_latency_ms",
                "cgroup_memory_peak_kib",
            ):
                if wr.get(wr_field) is not None:
                    errors.append(
                        "{}: not_run phase must keep worker_resources.{} as null".format(
                            name, wr_field
                        )
                    )

    audit = phase.get("audit")
    if not isinstance(audit, dict):
        errors.append("{}: audit must be a JSON object".format(name))
        audit_ok = False
    else:
        audit_ok = True
        ws = audit.get("window_start_jst")
        we = audit.get("window_end_jst")
        ws_dt = None
        we_dt = None
        if ws is not None:
            ws_dt = _parse_jst_timestamp(ws)
            if ws_dt is None:
                errors.append(
                    "{}: audit.window_start_jst must be a valid ISO-8601 +09:00 timestamp or null".format(
                        name
                    )
                )
        if we is not None:
            we_dt = _parse_jst_timestamp(we)
            if we_dt is None:
                errors.append(
                    "{}: audit.window_end_jst must be a valid ISO-8601 +09:00 timestamp or null".format(
                        name
                    )
                )
        if ws_dt is not None and we_dt is not None and ws_dt > we_dt:
            errors.append("{}: audit.window_start_jst must not be after window_end_jst".format(name))

        for int_field in ("avc_denied", "user_avc_count", "audit_lost"):
            val = audit.get(int_field)
            if val is not None and (not _is_strict_int(val) or val < 0):
                errors.append(
                    "{}: audit.{} must be a non-negative int or null".format(name, int_field)
                )
            if status == "not_run" and val is not None:
                errors.append(
                    "{}: not_run phase must keep audit.{} as null".format(name, int_field)
                )

        blockers = audit.get("observed_blockers")
        if not isinstance(blockers, list):
            errors.append("{}: audit.observed_blockers must be a list of strings".format(name))
        else:
            for bidx, blocker in enumerate(blockers):
                if not _is_non_empty_str(blocker):
                    errors.append(
                        "{}: audit.observed_blockers[{}] must be a non-empty string".format(
                            name, bidx
                        )
                    )

    if not isinstance(phase.get("notes"), str):
        errors.append("{}: notes must be a string".format(name))

    if name in ("vulkan_vram_stress", "vulkan_interconnect_stress") and status == "pass":
        if metrics_ok and audit_ok:
            reasons = []
            if metrics.get("backend") != "vulkan_hardware":
                reasons.append("backend must be vulkan_hardware")
            if metrics.get("termination_reason") != "completed":
                reasons.append("termination_reason must be completed")
            de = metrics.get("data_errors")
            if not _is_strict_int(de) or de != 0:
                reasons.append("data_errors must be strict int 0")
            if metrics.get("passed") is not True:
                reasons.append("passed must be true")
            emw = metrics.get("expected_min_work")
            cw = metrics.get("completed_work")
            if not _is_strict_int(emw) or emw <= 0:
                reasons.append("expected_min_work must be strict int > 0")
            elif not _is_strict_int(cw) or cw < emw:
                reasons.append("completed_work must be strict int >= expected_min_work")
            if selinux_mode == "Enforcing":
                avc_denied = audit.get("avc_denied")
                audit_lost = audit.get("audit_lost")
                blockers = audit.get("observed_blockers")
                if not _is_strict_int(avc_denied) or avc_denied != 0:
                    reasons.append("Enforcing avc_denied must be strict int 0")
                if not _is_strict_int(audit_lost) or audit_lost != 0:
                    reasons.append("Enforcing audit_lost must be strict int 0")
                if isinstance(blockers, list) and any(
                    isinstance(b, str) and b.startswith("selinux_user_avc:")
                    for b in blockers
                ):
                    reasons.append("Enforcing observed_blockers must not contain selinux_user_avc:*")
            if reasons:
                errors.append("{}: pass invariant violated ({})".format(name, "; ".join(reasons)))
        else:
            errors.append("{}: pass invariant violated (malformed metrics or audit)".format(name))

    if name == "stress_cancel" and status == "pass":
        if metrics_ok and audit_ok:
            reasons = []
            if metrics.get("backend") != "vulkan_hardware":
                reasons.append("backend must be vulkan_hardware")
            if metrics.get("termination_reason") != "cancelled":
                reasons.append("termination_reason must be cancelled")
            if metrics.get("passed") is not False:
                reasons.append("passed must be false")
            de = metrics.get("data_errors")
            if not _is_strict_int(de) or de != 0:
                reasons.append("data_errors must be strict int 0")
            if selinux_mode == "Enforcing":
                avc_denied = audit.get("avc_denied")
                audit_lost = audit.get("audit_lost")
                blockers = audit.get("observed_blockers")
                if not _is_strict_int(avc_denied) or avc_denied != 0:
                    reasons.append("Enforcing avc_denied must be strict int 0")
                if not _is_strict_int(audit_lost) or audit_lost != 0:
                    reasons.append("Enforcing audit_lost must be strict int 0")
                if isinstance(blockers, list) and any(
                    isinstance(b, str) and b.startswith("selinux_user_avc:")
                    for b in blockers
                ):
                    reasons.append("Enforcing observed_blockers must not contain selinux_user_avc:*")
            if reasons:
                errors.append(
                    "{}: cancel pass invariant violated ({})".format(name, "; ".join(reasons))
                )
        else:
            errors.append("{}: cancel pass invariant violated (malformed metrics or audit)".format(name))


def _validate_privacy(strings, local_hostname, forbidden_tokens, errors):
    host = socket.gethostname() if local_hostname is _AUTO_LOCAL_HOSTNAME else local_hostname
    if isinstance(host, str):
        host_clean = host.strip()
        if host_clean and host_clean.lower() not in ("localhost", "localhost.localdomain"):
            host_lower = host_clean.lower()
            host_leaked = any(host_lower in text.lower() for text in strings)
            if not host_leaked and "." in host_clean:
                short = host_clean.split(".", 1)[0].strip()
                if len(short) >= 3 and short.lower() not in GENERIC_SHORT_HOSTNAMES:
                    short_re = re.compile(
                        r"(?<![A-Za-z0-9])" + re.escape(short) + r"(?![A-Za-z0-9])",
                        re.IGNORECASE,
                    )
                    host_leaked = any(short_re.search(text) for text in strings)
            if host_leaked:
                errors.append("PII_LEAK: local hostname detected")

    if forbidden_tokens:
        matched_forbidden = False
        for token in forbidden_tokens:
            if not isinstance(token, str) or not token:
                continue
            token_lower = token.lower()
            if any(token_lower in text.lower() for text in strings):
                matched_forbidden = True
                break
        if matched_forbidden:
            errors.append("PII_LEAK: forbidden token detected")

    seen_labels = set()
    for text in strings:
        for label, pattern in PII_PATTERNS:
            if label not in seen_labels and pattern.search(text):
                seen_labels.add(label)
                errors.append("PII_LEAK: {}".format(label))
        if "ipv4" not in seen_labels and _contains_ipv4(text):
            seen_labels.add("ipv4")
            errors.append("PII_LEAK: ipv4")
        if "ipv6" not in seen_labels and _contains_ipv6(text):
            seen_labels.add("ipv6")
            errors.append("PII_LEAK: ipv6")


def validate_receipt(doc, local_hostname=_AUTO_LOCAL_HOSTNAME, forbidden_tokens=()):
    """Validate a parsed physical-gpu-receipt.v1 JSON object.

    Returns a list of error strings (empty list on pass).
    """
    errors = []
    if not isinstance(doc, dict):
        errors.append("root receipt must be a JSON object")
        return errors

    strings, non_finite_found, depth_exceeded = _scan_tree(doc)
    if non_finite_found:
        errors.append("receipt contains non-finite float value (NaN/Infinity)")
    if depth_exceeded:
        errors.append("receipt exceeds maximum nesting depth ({})".format(MAX_NESTING_DEPTH))

    if doc.get("schema") != SCHEMA_VERSION:
        errors.append("schema must be {}".format(SCHEMA_VERSION))

    if not _in_str_set(doc.get("baseline_policy"), VALID_BASELINE_POLICIES):
        errors.append(
            "baseline_policy must be stock-v0.4.0-baseline or post-v0.4.0-remediated"
        )

    selinux_mode = _validate_provenance(doc.get("provenance"), errors)
    _validate_hardware_driver(doc.get("hardware_driver"), errors)
    unexec_items = _validate_unexecuted_items(doc.get("unexecuted_items"), errors)

    phases = doc.get("phases")
    if not isinstance(phases, dict):
        errors.append("phases must be a JSON object")
    else:
        for name in PHASES:
            if name not in phases:
                errors.append("missing phase: {}".format(name))
            else:
                _validate_phase(name, phases[name], selinux_mode, unexec_items, errors)
        for extra_key in sorted(
            (k for k in phases.keys() if not _in_str_set(k, PHASE_SET)),
            key=str,
        ):
            errors.append("unexpected phase: {}".format(extra_key))

    rv = doc.get("redaction_verified")
    if not isinstance(rv, dict):
        errors.append("redaction_verified must be a JSON object")
    else:
        for flag in REDACTION_FLAGS:
            if rv.get(flag) is not True:
                errors.append("redaction_verified.{} must be true".format(flag))

    _validate_privacy(strings, local_hostname, forbidden_tokens, errors)
    return errors


def _reject_json_constant(constant):
    raise ValueError("non-standard JSON constant not allowed: {!r}".format(constant))


def _reject_duplicate_keys(pairs):
    obj = {}
    for key, val in pairs:
        if key in obj:
            raise ValueError("duplicate JSON object key: {!r}".format(key))
        obj[key] = val
    return obj


def check_receipt_file(path, local_hostname=_AUTO_LOCAL_HOSTNAME, forbidden_tokens=()):
    """Read, parse, and validate a physical-gpu-receipt.v1 JSON file.

    Returns a list of error strings (empty list on pass). Never raises on
    missing files, malformed JSON, duplicate keys, non-finite constants, or
    excessively nested JSON.
    """
    path_str = str(path)
    try:
        with open(path_str, "r", encoding="utf-8") as fh:
            doc = json.load(
                fh,
                parse_constant=_reject_json_constant,
                object_pairs_hook=_reject_duplicate_keys,
            )
    except OSError as exc:
        return ["failed to read receipt file {}: {}".format(path_str, exc)]
    except (ValueError, RecursionError) as exc:
        return ["malformed JSON in {}: {}".format(path_str, exc)]
    return validate_receipt(
        doc,
        local_hostname=local_hostname,
        forbidden_tokens=forbidden_tokens,
    )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--forbid-token",
        action="append",
        default=[],
        metavar="STR",
        help="additional forbidden substring to reject (repeatable)",
    )
    parser.add_argument(
        "--no-local-hostname",
        action="store_true",
        help="skip local hostname leak check (for deterministic CI runners)",
    )
    parser.add_argument(
        "receipts",
        nargs="+",
        type=Path,
        metavar="RECEIPT_JSON",
        help="one or more physical-gpu-receipt.v1 JSON files to validate",
    )
    args = parser.parse_args(argv)

    local_hostname = None if args.no_local_hostname else _AUTO_LOCAL_HOSTNAME
    failures = []
    for path in args.receipts:
        errs = check_receipt_file(
            path,
            local_hostname=local_hostname,
            forbidden_tokens=args.forbid_token,
        )
        if errs:
            failures.append((path, errs))

    if failures:
        lines = []
        for path, errs in failures:
            lines.append("{}:".format(path.name))
            for err in errs:
                lines.append("- {}".format(err))
        sys.exit("RECEIPT VALIDATION FAILED:\n" + "\n".join(lines))

    for path in args.receipts:
        print("OK: physical-gpu-receipt.v1 schema + privacy gate passed ({})".format(path.name))


if __name__ == "__main__":
    main()
