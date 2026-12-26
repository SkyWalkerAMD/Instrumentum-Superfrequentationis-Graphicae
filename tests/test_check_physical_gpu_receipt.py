#!/usr/bin/env python3
"""Unit and mutation test suite for scripts/check-physical-gpu-receipt.py.

Compatible with stdlib-only Python 3.6.8+ (Rocky Linux 8 / EL8 baseline).
"""

import ast
import copy
import importlib.util
import json
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile
import time
import unittest


REPO_ROOT = Path(__file__).resolve().parents[1]
CHECKER_PATH = REPO_ROOT / "scripts" / "check-physical-gpu-receipt.py"
TEST_PATH = Path(__file__).resolve()
DOC_PATH = REPO_ROOT / "docs" / "V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md"

_SPEC = importlib.util.spec_from_file_location("check_physical_gpu_receipt", str(CHECKER_PATH))
checker = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(checker)


def extract_doc_section_5_3_json():
    """Extract the live JSON template from docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md §5.3."""
    text = DOC_PATH.read_text(encoding="utf-8")
    marker = "### 5.3 "
    start = text.find(marker)
    if start < 0:
        raise AssertionError("could not find section 5.3 heading in {}".format(DOC_PATH))
    next_heading = text.find("\n### 5.4 ", start)
    section = text[start:next_heading] if next_heading > start else text[start:]
    match = re.search(r"```json\s*\n(.*?)\n```", section, re.DOTALL)
    if not match:
        raise AssertionError("could not find fenced json block in section 5.3")
    return match.group(1)


def run_cli(paths, extra_args=()):
    cmd = [sys.executable, "-B", str(CHECKER_PATH)]
    cmd.extend(extra_args)
    cmd.extend(str(p) for p in paths)
    return subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
    )


def make_not_run_phase(notes="Not executed in fixture."):
    return {
        "status": "not_run",
        "simulated": None,
        "metrics": {
            "backend": None,
            "expected_min_work": None,
            "vram_gib_s": None,
            "interconnect_gb_s": None,
            "completed_work": None,
            "data_errors": None,
            "termination_reason": None,
            "passed": None,
            "measurement_bytes": None,
            "measurement_elapsed_ns": None,
            "measurement_time_basis": None,
        },
        "worker_resources": {
            "vm_hwm_kib": None,
            "vm_rss_kib": None,
            "threads": None,
            "exit_latency_ms": None,
        },
        "audit": {
            "window_start_jst": None,
            "window_end_jst": None,
            "avc_denied": None,
            "user_avc_count": None,
            "audit_lost": None,
            "observed_blockers": [],
        },
        "notes": notes,
    }


def make_clean_audit():
    return {
        "window_start_jst": "2026-12-26T10:00:00+09:00",
        "window_end_jst": "2026-12-26T10:01:00+09:00",
        "avc_denied": 0,
        "user_avc_count": 0,
        "audit_lost": 0,
        "observed_blockers": [],
    }


def make_nvidia_enforcing_passing_receipt():
    def ok_non_stress(notes, extra=None):
        metrics = {
            "backend": None,
            "expected_min_work": None,
            "vram_gib_s": None,
            "interconnect_gb_s": None,
            "completed_work": None,
            "data_errors": None,
            "termination_reason": None,
            "passed": None,
            "measurement_bytes": None,
            "measurement_elapsed_ns": None,
            "measurement_time_basis": None,
        }
        if extra is not None:
            metrics["extra"] = extra
        return {
            "status": "pass",
            "simulated": False,
            "metrics": metrics,
            "worker_resources": {
                "vm_hwm_kib": None,
                "vm_rss_kib": None,
                "threads": None,
                "exit_latency_ms": None,
            },
            "audit": make_clean_audit(),
            "notes": notes,
        }

    return {
        "schema": "physical-gpu-receipt.v1",
        "baseline_policy": "post-v0.4.0-remediated",
        "provenance": {
            "isg_version": "0.5.0",
            "commit": "d1ff6b9b783dd977ac7f215d55495eef3990ee88",
            "core_pkg_sha256": "a623dd40a637d75a1f28b98c5e895a284c1118d08041ad012226ce72aaa8952d",
            "gui_pkg_sha256": "bc450cedea5e3f4372a773ae672ae9f17a63d6840d51261d68e5acefa994eeb4",
            "package_kind": "rpm",
            "operator_role": "isg_admin",
            "timestamp_jst": "2026-12-26T10:30:00+09:00",
            "distro": "Rocky Linux 9.9",
            "kernel": "5.14.0-570.el9.x86_64",
            "selinux_mode": "Enforcing",
            "systemd_version": "252 (252-46.el9)",
        },
        "hardware_driver": {
            "vendor": "nvidia",
            "gpu_model": "NVIDIA RTX 4090 (synthetic unit fixture)",
            "pci_vendor_device": "10de:2684",
            "driver_version": "570.124.06",
            "kernel_module_flavor": "nvidia-open",
            "vulkan_icds_present": ["nvidia_icd.json"],
            "render_node_group_mode": "root:render 0660",
            "ppfeaturemask": None,
            "rebar_enabled": True,
            "display_attached": True,
            "nvidia_drm_modeset": "Y",
        },
        "phases": {
            "read_only_telemetry": ok_non_stress(
                "NVML read-only telemetry verified.",
                extra={"readings_ok": 18, "readings_unavailable": 2, "readings_unsupported": 1},
            ),
            "drm_display": ok_non_stress(
                "DRM connectors matched sysfs.",
                extra={"connector_count": 2, "connected_count": 1, "enabled_count": 1},
            ),
            "tuning_read": ok_non_stress("Physical vf.read returned -32004 unsupported."),
            "write_rejection_check": ok_non_stress("Physical vf.write rejected cleanly."),
            "vulkan_vram_stress": {
                "status": "pass",
                "simulated": False,
                "metrics": {
                    "backend": "vulkan_hardware",
                    "expected_min_work": 65536,
                    "vram_gib_s": 412.5,
                    "interconnect_gb_s": None,
                    "completed_work": 65536,
                    "data_errors": 0,
                    "termination_reason": "completed",
                    "passed": True,
                    "measurement_bytes": 524288,
                    "measurement_elapsed_ns": 1183,
                    "measurement_time_basis": "device_timestamp",
                },
                "worker_resources": {
                    "vm_hwm_kib": 142336,
                    "vm_rss_kib": 118784,
                    "threads": 6,
                    "exit_latency_ms": 48.2,
                    "cgroup_memory_peak_kib": 150000,
                },
                "audit": make_clean_audit(),
                "notes": "NVIDIA VRAM hardware Vulkan compute completed.",
            },
            "vulkan_interconnect_stress": {
                "status": "pass",
                "simulated": False,
                "metrics": {
                    "backend": "vulkan_hardware",
                    "expected_min_work": 65536,
                    "vram_gib_s": None,
                    "interconnect_gb_s": 24.8,
                    "completed_work": 65536,
                    "data_errors": 0,
                    "termination_reason": "completed",
                    "passed": True,
                    "measurement_bytes": 524288,
                    "measurement_elapsed_ns": 21140,
                    "measurement_time_basis": "host_round_trip",
                },
                "worker_resources": {
                    "vm_hwm_kib": 140288,
                    "vm_rss_kib": 115200,
                    "threads": 6,
                    "exit_latency_ms": 51.0,
                    "cgroup_memory_peak_kib": 148000,
                },
                "audit": make_clean_audit(),
                "notes": "NVIDIA interconnect hardware Vulkan compute completed.",
            },
            "stress_cancel": {
                "status": "pass",
                "simulated": False,
                "metrics": {
                    "backend": "vulkan_hardware",
                    "expected_min_work": 67108864,
                    "vram_gib_s": None,
                    "interconnect_gb_s": None,
                    "completed_work": 131072,
                    "data_errors": 0,
                    "termination_reason": "cancelled",
                    "passed": False,
                    "measurement_bytes": None,
                    "measurement_elapsed_ns": None,
                    "measurement_time_basis": None,
                },
                "worker_resources": {
                    "vm_hwm_kib": 141000,
                    "vm_rss_kib": 116000,
                    "threads": 6,
                    "exit_latency_ms": 62.5,
                    "cgroup_memory_peak_kib": 149000,
                },
                "audit": make_clean_audit(),
                "notes": "Cancelled mid-run; worker cgroup exited cleanly.",
            },
            "nv_accept_hardware": ok_non_stress("Reversible trial and watchdog rollback passed."),
        },
        "unexecuted_items": [],
        "redaction_verified": {
            "no_hostnames_or_lab_names": True,
            "no_serials_or_uuids": True,
            "no_ip_mac_or_private_paths": True,
            "raw_evidence_retained_locally_only": True,
        },
    }


def make_amd_passing_receipt_with_sub_runs():
    doc = make_nvidia_enforcing_passing_receipt()
    doc["provenance"]["package_kind"] = "deb"
    doc["provenance"]["core_pkg_sha256"] = (
        "b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e"
    )
    doc["provenance"]["gui_pkg_sha256"] = None
    doc["provenance"]["distro"] = "Ubuntu 24.04.2 LTS"
    doc["provenance"]["kernel"] = "6.8.0-49-generic"
    doc["provenance"]["selinux_mode"] = "Unavailable"
    doc["provenance"]["systemd_version"] = "255 (255.4-1ubuntu8.4)"
    doc["hardware_driver"] = {
        "vendor": "amd",
        "gpu_model": "AMD Radeon RX 7900 XTX (synthetic unit fixture)",
        "pci_vendor_device": "1002:744c",
        "driver_version": "amdgpu (kernel 6.8.0) / Mesa 24.2.8",
        "kernel_module_flavor": "amdgpu-in-tree",
        "vulkan_icds_present": ["radeon_icd.x86_64.json"],
        "render_node_group_mode": "root:render 0660",
        "ppfeaturemask": "0xffffffff",
        "rebar_enabled": True,
        "display_attached": False,
        "nvidia_drm_modeset": None,
    }
    doc["phases"]["vulkan_vram_stress"]["metrics"]["sub_runs"] = [
        {
            "expected_min_work": 65536,
            "vram_gib_s": 510.2,
            "interconnect_gb_s": None,
            "completed_work": 65536,
            "data_errors": 0,
            "termination_reason": "completed",
            "passed": True,
        },
        {
            "expected_min_work": 65539,
            "vram_gib_s": None,
            "interconnect_gb_s": None,
            "completed_work": 65539,
            "data_errors": 0,
            "termination_reason": "completed",
            "passed": True,
        },
    ]
    doc["phases"]["nv_accept_hardware"] = make_not_run_phase(
        "AMD host: accept --hardware requires NVML."
    )
    doc["unexecuted_items"] = [
        {
            "item": "nv_accept_hardware",
            "reason": "not_applicable_vendor",
            "detail": "Stock isgctl accept --hardware targets NVML only.",
        },
    ]
    return doc


def make_stock_enforcing_blocked_receipt():
    doc = make_nvidia_enforcing_passing_receipt()
    doc["baseline_policy"] = "stock-v0.4.0-baseline"
    doc["provenance"]["isg_version"] = "0.4.0"
    blocked_audit = {
        "window_start_jst": "2026-12-26T11:00:00+09:00",
        "window_end_jst": "2026-12-26T11:00:15+09:00",
        "avc_denied": 0,
        "user_avc_count": 1,
        "audit_lost": 0,
        "observed_blockers": [
            "selinux_user_avc:isgd_t->isg_compute_unit_t:service:start",
        ],
    }
    for stress_phase in ("vulkan_vram_stress", "vulkan_interconnect_stress", "stress_cancel"):
        doc["phases"][stress_phase] = {
            "status": "blocked",
            "simulated": False,
            "metrics": {
                "backend": None,
                "expected_min_work": 65536,
                "vram_gib_s": None,
                "interconnect_gb_s": None,
                "completed_work": 0,
                "data_errors": 0,
                "termination_reason": "unsupported",
                "passed": False,
                "measurement_bytes": None,
                "measurement_elapsed_ns": None,
                "measurement_time_basis": None,
            },
            "worker_resources": {
                "vm_hwm_kib": None,
                "vm_rss_kib": None,
                "threads": None,
                "exit_latency_ms": None,
            },
            "audit": copy.deepcopy(blocked_audit),
            "notes": "Blocked on stock v0.4.0 SELinux RefUnit USER_AVC.",
        }
    doc["phases"]["nv_accept_hardware"] = make_not_run_phase(
        "Skipped on stock v0.4.0 due to quantized rollback risk."
    )
    doc["unexecuted_items"] = [
        {
            "item": "nv_accept_hardware",
            "reason": "blocked_by_v040_baseline",
            "detail": "Deferred pending post-v0.4.0 quantized rollback remediation.",
        },
    ]
    return doc


class CheckPhysicalGpuReceiptTest(unittest.TestCase):
    def assert_errors_contain(self, errs, fragment):
        joined = "\n".join(errs)
        self.assertTrue(errs, "expected validation error containing {!r}, got pass".format(fragment))
        self.assertIn(fragment, joined)

    # --- 5 positive tests ---

    def test_01_doc_section_5_3_template_passes_cli(self):
        raw_json = extract_doc_section_5_3_json()
        parsed = json.loads(raw_json)
        self.assertEqual(parsed.get("schema"), "physical-gpu-receipt.v1")
        with tempfile.TemporaryDirectory() as tmp:
            receipt = Path(tmp) / "doc-section-5-3.json"
            receipt.write_text(raw_json + "\n", encoding="utf-8")
            res = run_cli([receipt], extra_args=("--no-local-hostname",))
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
            self.assertIn(
                "OK: physical-gpu-receipt.v1 schema + privacy gate passed (doc-section-5-3.json)",
                res.stdout,
            )

    def test_02_full_nvidia_enforcing_passing_receipt(self):
        doc = make_nvidia_enforcing_passing_receipt()
        errs = checker.validate_receipt(doc, local_hostname=None)
        self.assertEqual(errs, [])

    def test_03_full_amd_passing_receipt_with_sub_runs(self):
        doc = make_amd_passing_receipt_with_sub_runs()
        errs = checker.validate_receipt(doc, local_hostname=None)
        self.assertEqual(errs, [])

    def test_04_stock_v040_baseline_enforcing_blocked_receipt(self):
        doc = make_stock_enforcing_blocked_receipt()
        errs = checker.validate_receipt(doc, local_hostname=None)
        self.assertEqual(errs, [])

    def test_05_multi_file_cli_batch(self):
        with tempfile.TemporaryDirectory() as tmp:
            p1 = Path(tmp) / "nv.json"
            p2 = Path(tmp) / "amd.json"
            p3 = Path(tmp) / "bad.json"
            p1.write_text(json.dumps(make_nvidia_enforcing_passing_receipt()), encoding="utf-8")
            p2.write_text(json.dumps(make_amd_passing_receipt_with_sub_runs()), encoding="utf-8")
            bad = make_amd_passing_receipt_with_sub_runs()
            bad["schema"] = "wrong"
            p3.write_text(json.dumps(bad), encoding="utf-8")

            ok_res = run_cli([p1, p2], extra_args=("--no-local-hostname",))
            self.assertEqual(ok_res.returncode, 0, ok_res.stderr + ok_res.stdout)
            self.assertIn("(nv.json)", ok_res.stdout)
            self.assertIn("(amd.json)", ok_res.stdout)

            fail_res = run_cli([p1, p3], extra_args=("--no-local-hostname",))
            self.assertNotEqual(fail_res.returncode, 0)
            self.assertIn("RECEIPT VALIDATION FAILED:", fail_res.stderr)
            self.assertIn("bad.json", fail_res.stderr)
            self.assertNotIn("OK:", fail_res.stdout)

    # --- 11 schema/provenance mutation tests ---

    def test_06_non_object_malformed_json_and_missing_file_no_traceback(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does-not-exist.json"
            res_missing = run_cli([missing], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res_missing.returncode, 0)
            self.assertNotIn("Traceback", res_missing.stderr)
            self.assertIn("RECEIPT VALIDATION FAILED:", res_missing.stderr)

            malformed = Path(tmp) / "broken.json"
            malformed.write_text("{not valid json", encoding="utf-8")
            res_malformed = run_cli([malformed], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res_malformed.returncode, 0)
            self.assertNotIn("Traceback", res_malformed.stderr)
            self.assertIn("malformed JSON", res_malformed.stderr)

            non_obj = Path(tmp) / "array.json"
            non_obj.write_text("[]", encoding="utf-8")
            res_arr = run_cli([non_obj], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res_arr.returncode, 0)
            self.assertNotIn("Traceback", res_arr.stderr)
            self.assertIn("root receipt must be a JSON object", res_arr.stderr)

        # Nested non-dict containers must never raise AttributeError.
        for key in ("provenance", "hardware_driver", "phases", "redaction_verified"):
            doc = make_nvidia_enforcing_passing_receipt()
            doc[key] = []
            errs = checker.validate_receipt(doc, local_hostname=None)
            self.assert_errors_contain(errs, "{} must be a JSON object".format(key))

        doc_phase = make_nvidia_enforcing_passing_receipt()
        doc_phase["phases"]["drm_display"] = "not-an-object"
        self.assert_errors_contain(
            checker.validate_receipt(doc_phase, local_hostname=None),
            "drm_display: phase entry must be a JSON object",
        )

        for sub in ("metrics", "worker_resources", "audit"):
            doc_sub = make_nvidia_enforcing_passing_receipt()
            doc_sub["phases"]["vulkan_vram_stress"][sub] = []
            self.assert_errors_contain(
                checker.validate_receipt(doc_sub, local_hostname=None),
                "vulkan_vram_stress: {} must be a JSON object".format(sub),
            )

    def test_07_wrong_schema_rejected(self):
        for bad in ("physical-gpu-receipt.v2", "", None, 123):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["schema"] = bad
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "schema must be physical-gpu-receipt.v1",
            )

    def test_08_wrong_baseline_policy_rejected(self):
        for bad in ("custom-policy", "", None):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["baseline_policy"] = bad
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "baseline_policy must be",
            )

    def test_09_bad_timestamp_jst_rejected(self):
        bad_timestamps = (
            "2026-12-25T23:30:00Z",
            "2026-12-25T23:30:00-05:00",
            "garbage+09:00",
            "2026-02-30T12:00:00+09:00",
            "2026-13-01T10:00:00+09:00",
            "2026-12-25T25:00:00+09:00",
            None,
        )
        for bad_ts in bad_timestamps:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["provenance"]["timestamp_jst"] = bad_ts
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "provenance.timestamp_jst",
            )

    def test_10_raw_username_in_operator_role_rejected(self):
        for bad_role in ("alice", "administrator", "monitor", "", None):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["provenance"]["operator_role"] = bad_role
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "provenance.operator_role",
            )

    def test_11_bad_commit_and_pkg_sha256_and_version_rejected(self):
        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["commit"] = "d1ff6b9"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.commit"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["commit"] = "D1FF6B9B783DD977AC7F215D55495EEF3990EE88"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.commit"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["core_pkg_sha256"] = "not-a-sha256"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.core_pkg_sha256"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["gui_pkg_sha256"] = "ABCD" * 16
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.gui_pkg_sha256"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["isg_version"] = "v0.4.0"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.isg_version"
        )

    def test_12_bad_package_kind_selinux_mode_and_empty_strings_rejected(self):
        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["package_kind"] = "tarball"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.package_kind"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["provenance"]["selinux_mode"] = "enforcing"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "provenance.selinux_mode"
        )

        for field in ("distro", "kernel", "systemd_version"):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["provenance"][field] = "   "
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "provenance.{}".format(field),
            )

        for field in ("gpu_model", "driver_version"):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["hardware_driver"][field] = ""
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "hardware_driver.{}".format(field),
            )

    def test_13_bad_vendor_pci_and_kernel_module_flavor_mismatch_rejected(self):
        doc = make_nvidia_enforcing_passing_receipt()
        doc["hardware_driver"]["vendor"] = "intel"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None), "hardware_driver.vendor"
        )

        doc = make_nvidia_enforcing_passing_receipt()
        doc["hardware_driver"]["pci_vendor_device"] = "10DE:2684"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "hardware_driver.pci_vendor_device",
        )

        # Vendor / PCI prefix mismatch.
        doc = make_nvidia_enforcing_passing_receipt()
        doc["hardware_driver"]["pci_vendor_device"] = "1002:744c"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "does not match vendor nvidia",
        )

        # Vendor / kernel module flavor mismatch.
        doc = make_nvidia_enforcing_passing_receipt()
        doc["hardware_driver"]["kernel_module_flavor"] = "amdgpu-in-tree"
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "incompatible with vendor nvidia",
        )

        doc_amd = make_amd_passing_receipt_with_sub_runs()
        doc_amd["hardware_driver"]["kernel_module_flavor"] = "nvidia-open"
        self.assert_errors_contain(
            checker.validate_receipt(doc_amd, local_hostname=None),
            "incompatible with vendor amd",
        )

        doc_amd2 = make_amd_passing_receipt_with_sub_runs()
        doc_amd2["hardware_driver"]["kernel_module_flavor"] = "unknown-kmod"
        self.assert_errors_contain(
            checker.validate_receipt(doc_amd2, local_hostname=None),
            "hardware_driver.kernel_module_flavor",
        )

    def test_14_nvidia_non_null_ppfeaturemask_and_malformed_amd_ppfeaturemask_rejected(self):
        doc_nv = make_nvidia_enforcing_passing_receipt()
        doc_nv["hardware_driver"]["ppfeaturemask"] = "0xffffffff"
        self.assert_errors_contain(
            checker.validate_receipt(doc_nv, local_hostname=None),
            "hardware_driver.ppfeaturemask must be null for nvidia",
        )

        for bad_mask in ("ffffffff", "0xzzzz", "", 4294967295):
            doc_amd = make_amd_passing_receipt_with_sub_runs()
            doc_amd["hardware_driver"]["ppfeaturemask"] = bad_mask
            self.assert_errors_contain(
                checker.validate_receipt(doc_amd, local_hostname=None),
                "hardware_driver.ppfeaturemask",
            )

    def test_15_vulkan_icds_path_traversal_and_bad_render_node_group_mode_rejected(self):
        bad_icds = (
            ["/usr/share/vulkan/icd.d/radeon_icd.x86_64.json"],
            ["../radeon_icd.json"],
            ["sub\\nvidia_icd.json"],
            [".."],
            [""],
            "radeon_icd.json",
        )
        for bad in bad_icds:
            doc = make_amd_passing_receipt_with_sub_runs()
            doc["hardware_driver"]["vulkan_icds_present"] = bad
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "hardware_driver.vulkan_icds_present",
            )

        bad_modes = (
            "root:render 660",
            "root:render 0888",
            "root 0660",
            "root:render 0660 extra",
            "",
            None,
        )
        for bad_mode in bad_modes:
            doc = make_amd_passing_receipt_with_sub_runs()
            doc["hardware_driver"]["render_node_group_mode"] = bad_mode
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "hardware_driver.render_node_group_mode",
            )

    def test_16_missing_or_extra_phase_key_rejected(self):
        doc_missing = make_nvidia_enforcing_passing_receipt()
        del doc_missing["phases"]["drm_display"]
        self.assert_errors_contain(
            checker.validate_receipt(doc_missing, local_hostname=None),
            "missing phase: drm_display",
        )

        doc_extra = make_nvidia_enforcing_passing_receipt()
        doc_extra["phases"]["vulkan_vram_stres"] = make_not_run_phase()
        self.assert_errors_contain(
            checker.validate_receipt(doc_extra, local_hostname=None),
            "unexpected phase: vulkan_vram_stres",
        )

    # --- 9 phase / cross-field mutation tests ---

    def test_17_not_run_missing_from_unexecuted_items_or_bad_reason_rejected(self):
        doc = make_amd_passing_receipt_with_sub_runs()
        doc["unexecuted_items"] = []
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "nv_accept_hardware: not_run phase must be listed in unexecuted_items",
        )

        doc_bad_reason = make_amd_passing_receipt_with_sub_runs()
        doc_bad_reason["unexecuted_items"][0]["reason"] = "skipped_randomly"
        self.assert_errors_contain(
            checker.validate_receipt(doc_bad_reason, local_hostname=None),
            "unexecuted_items[0].reason invalid",
        )

        doc_empty_detail = make_amd_passing_receipt_with_sub_runs()
        doc_empty_detail["unexecuted_items"][0]["detail"] = ""
        self.assert_errors_contain(
            checker.validate_receipt(doc_empty_detail, local_hostname=None),
            "unexecuted_items[0].detail",
        )

        doc_non_list = make_amd_passing_receipt_with_sub_runs()
        doc_non_list["unexecuted_items"] = {}
        self.assert_errors_contain(
            checker.validate_receipt(doc_non_list, local_hostname=None),
            "unexecuted_items must be a list",
        )

    def test_18_not_run_with_simulated_false_or_fabricated_zero_rejected(self):
        doc = make_amd_passing_receipt_with_sub_runs()
        doc["phases"]["nv_accept_hardware"]["simulated"] = False
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "nv_accept_hardware: not_run phase must have simulated=null",
        )

        for field, val in (
            ("completed_work", 0),
            ("data_errors", 0),
            ("vram_gib_s", 0.0),
            ("expected_min_work", 0),
        ):
            doc_z = make_amd_passing_receipt_with_sub_runs()
            doc_z["phases"]["nv_accept_hardware"]["metrics"][field] = val
            self.assert_errors_contain(
                checker.validate_receipt(doc_z, local_hostname=None),
                "not_run phase must keep metrics.{} as null".format(field),
            )

        doc_wr = make_amd_passing_receipt_with_sub_runs()
        doc_wr["phases"]["nv_accept_hardware"]["worker_resources"]["vm_hwm_kib"] = 0
        self.assert_errors_contain(
            checker.validate_receipt(doc_wr, local_hostname=None),
            "not_run phase must keep worker_resources.vm_hwm_kib as null",
        )

        doc_sr = make_amd_passing_receipt_with_sub_runs()
        doc_sr["phases"]["nv_accept_hardware"]["metrics"]["sub_runs"] = [{"completed_work": 0}]
        self.assert_errors_contain(
            checker.validate_receipt(doc_sr, local_hostname=None),
            "not_run phase must not have non-empty metrics.sub_runs",
        )

    def test_19_executed_phase_with_simulated_true_or_null_rejected(self):
        for sim_val in (True, None):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["read_only_telemetry"]["simulated"] = sim_val
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "read_only_telemetry: executed physical phase must have simulated=false",
            )

    def test_20_stress_pass_invariants_and_bool_as_int_rejected(self):
        cases = (
            ("backend", "vulkan_software", "backend must be vulkan_hardware"),
            ("backend", "simulator", "backend must be vulkan_hardware"),
            ("data_errors", 1, "data_errors must be strict int 0"),
            ("data_errors", False, "metrics.data_errors must be a non-negative int or null"),
            ("completed_work", 1024, "completed_work must be strict int >= expected_min_work"),
            ("completed_work", True, "metrics.completed_work must be a non-negative int or null"),
            ("expected_min_work", 0, "expected_min_work must be strict int > 0"),
            ("expected_min_work", True, "metrics.expected_min_work must be a non-negative int or null"),
            ("passed", False, "passed must be true"),
        )
        for field, val, fragment in cases:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["vulkan_vram_stress"]["metrics"][field] = val
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                fragment,
            )

    def test_21_enforcing_stress_pass_audit_invariants_rejected(self):
        cases = (
            ("avc_denied", 1, "Enforcing avc_denied must be strict int 0"),
            ("avc_denied", None, "Enforcing avc_denied must be strict int 0"),
            ("avc_denied", False, "audit.avc_denied must be a non-negative int or null"),
            ("audit_lost", 1, "Enforcing audit_lost must be strict int 0"),
            ("audit_lost", False, "audit.audit_lost must be a non-negative int or null"),
            (
                "observed_blockers",
                ["selinux_user_avc:isgd_t->isg_compute_unit_t:service:start"],
                "selinux_user_avc:*",
            ),
        )
        for field, val, fragment in cases:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["vulkan_vram_stress"]["audit"][field] = val
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                fragment,
            )

    def test_22_unit_cross_contamination_including_sub_runs_rejected(self):
        doc_vram = make_nvidia_enforcing_passing_receipt()
        doc_vram["phases"]["vulkan_vram_stress"]["metrics"]["interconnect_gb_s"] = 12.3
        self.assert_errors_contain(
            checker.validate_receipt(doc_vram, local_hostname=None),
            "interconnect_gb_s must be null on vram workload",
        )

        doc_ic = make_nvidia_enforcing_passing_receipt()
        doc_ic["phases"]["vulkan_interconnect_stress"]["metrics"]["vram_gib_s"] = 100.0
        self.assert_errors_contain(
            checker.validate_receipt(doc_ic, local_hostname=None),
            "vram_gib_s must be null on interconnect workload",
        )

        doc_sr_vram = make_amd_passing_receipt_with_sub_runs()
        doc_sr_vram["phases"]["vulkan_vram_stress"]["metrics"]["sub_runs"][0][
            "interconnect_gb_s"
        ] = 15.0
        self.assert_errors_contain(
            checker.validate_receipt(doc_sr_vram, local_hostname=None),
            "metrics.sub_runs[0]: interconnect_gb_s must be null on vram workload",
        )

        doc_sr_ic = make_amd_passing_receipt_with_sub_runs()
        doc_sr_ic["phases"]["vulkan_interconnect_stress"]["metrics"]["sub_runs"] = [
            {
                "expected_min_work": 65536,
                "vram_gib_s": 250.0,
                "interconnect_gb_s": 22.0,
                "completed_work": 65536,
                "data_errors": 0,
                "termination_reason": "completed",
                "passed": True,
            }
        ]
        self.assert_errors_contain(
            checker.validate_receipt(doc_sr_ic, local_hostname=None),
            "metrics.sub_runs[0]: vram_gib_s must be null on interconnect workload",
        )

    def test_23_stress_cancel_pass_invariants_rejected(self):
        doc1 = make_nvidia_enforcing_passing_receipt()
        doc1["phases"]["stress_cancel"]["metrics"]["termination_reason"] = "completed"
        self.assert_errors_contain(
            checker.validate_receipt(doc1, local_hostname=None),
            "stress_cancel: cancel pass invariant violated",
        )

        doc2 = make_nvidia_enforcing_passing_receipt()
        doc2["phases"]["stress_cancel"]["metrics"]["passed"] = True
        self.assert_errors_contain(
            checker.validate_receipt(doc2, local_hostname=None),
            "stress_cancel: cancel pass invariant violated",
        )

    def test_24_bad_termination_reason_backend_time_basis_and_audit_windows_rejected(self):
        doc_term = make_nvidia_enforcing_passing_receipt()
        doc_term["phases"]["read_only_telemetry"]["metrics"]["termination_reason"] = "mystery"
        self.assert_errors_contain(
            checker.validate_receipt(doc_term, local_hostname=None),
            "invalid metrics.termination_reason",
        )

        doc_sr_term = make_amd_passing_receipt_with_sub_runs()
        doc_sr_term["phases"]["vulkan_vram_stress"]["metrics"]["sub_runs"][0][
            "termination_reason"
        ] = "mystery"
        self.assert_errors_contain(
            checker.validate_receipt(doc_sr_term, local_hostname=None),
            "metrics.sub_runs[0].termination_reason is invalid",
        )

        doc_backend = make_nvidia_enforcing_passing_receipt()
        doc_backend["phases"]["read_only_telemetry"]["metrics"]["backend"] = "rocm"
        self.assert_errors_contain(
            checker.validate_receipt(doc_backend, local_hostname=None),
            "invalid metrics.backend",
        )

        doc_basis = make_nvidia_enforcing_passing_receipt()
        doc_basis["phases"]["vulkan_vram_stress"]["metrics"]["measurement_time_basis"] = "wall_clock"
        self.assert_errors_contain(
            checker.validate_receipt(doc_basis, local_hostname=None),
            "invalid metrics.measurement_time_basis",
        )

        doc_ws = make_nvidia_enforcing_passing_receipt()
        doc_ws["phases"]["read_only_telemetry"]["audit"]["window_start_jst"] = (
            "2026-02-30T10:00:00+09:00"
        )
        self.assert_errors_contain(
            checker.validate_receipt(doc_ws, local_hostname=None),
            "audit.window_start_jst",
        )

        doc_we = make_nvidia_enforcing_passing_receipt()
        doc_we["phases"]["read_only_telemetry"]["audit"]["window_end_jst"] = (
            "2026-12-26T10:00:00Z"
        )
        self.assert_errors_contain(
            checker.validate_receipt(doc_we, local_hostname=None),
            "audit.window_end_jst",
        )

        doc_inv = make_nvidia_enforcing_passing_receipt()
        doc_inv["phases"]["read_only_telemetry"]["audit"]["window_start_jst"] = (
            "2026-12-26T10:05:00+09:00"
        )
        doc_inv["phases"]["read_only_telemetry"]["audit"]["window_end_jst"] = (
            "2026-12-26T10:01:00+09:00"
        )
        self.assert_errors_contain(
            checker.validate_receipt(doc_inv, local_hostname=None),
            "window_start_jst must not be after window_end_jst",
        )

    def test_25_redaction_verified_any_false_rejected(self):
        for flag in (
            "no_hostnames_or_lab_names",
            "no_serials_or_uuids",
            "no_ip_mac_or_private_paths",
            "raw_evidence_retained_locally_only",
        ):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["redaction_verified"][flag] = False
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "redaction_verified.{} must be true".format(flag),
            )

    # --- 5 privacy / PII mutation tests ---

    def test_26_pii_local_hostname_and_forbid_token_and_no_local_hostname(self):
        doc = make_nvidia_enforcing_passing_receipt()
        doc["phases"]["read_only_telemetry"]["notes"] = "Captured on synthetic-node-alpha."
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname="synthetic-node-alpha"),
            "PII_LEAK: local hostname detected",
        )
        self.assertEqual(
            checker.validate_receipt(doc, local_hostname=None),
            [],
        )

        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "token.json"
            p.write_text(json.dumps(doc), encoding="utf-8")
            res_forbid = run_cli(
                [p],
                extra_args=(
                    "--no-local-hostname",
                    "--forbid-token",
                    "unused-token",
                    "--forbid-token",
                    "SYNTHETIC-NODE-ALPHA",
                ),
            )
            self.assertNotEqual(res_forbid.returncode, 0)
            self.assertIn("PII_LEAK: forbidden token detected", res_forbid.stderr)
            self.assertNotIn("SYNTHETIC-NODE-ALPHA", res_forbid.stderr)

            # Verify live socket.gethostname() detection ON by default and disabled by --no-local-hostname.
            real_host = socket.gethostname().strip()
            if real_host and real_host.lower() not in ("localhost", "localhost.localdomain"):
                doc_host = make_nvidia_enforcing_passing_receipt()
                doc_host["phases"]["drm_display"]["notes"] = "Leaked " + real_host
                p_host = Path(tmp) / "host.json"
                p_host.write_text(json.dumps(doc_host), encoding="utf-8")
                res_default = run_cli([p_host])
                self.assertNotEqual(res_default.returncode, 0)
                self.assertIn("PII_LEAK: local hostname detected", res_default.stderr)
                res_skip = run_cli([p_host], extra_args=("--no-local-hostname",))
                self.assertEqual(res_skip.returncode, 0, res_skip.stderr + res_skip.stdout)

    def test_27_pii_gpu_uuid_and_generic_uuid_rejected(self):
        for payload, expected in (
            ("GPU-550e8400-e29b-41d4-a716-446655440000", "PII_LEAK: gpu_uuid"),
            ("GPU-12345678-abcd-ef01", "PII_LEAK: gpu_uuid"),
            ("550e8400-e29b-41d4-a716-446655440000", "PII_LEAK: uuid"),
        ):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["read_only_telemetry"]["notes"] = "id=" + payload
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                expected,
            )

    def test_28_pii_pci_bdf_4_and_8_digit_rejected(self):
        for bdf in ("0000:01:00.0", "0000:7e:00.0", "00000000:01:00.0"):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["read_only_telemetry"]["notes"] = "slot " + bdf
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "PII_LEAK: pci_bdf",
            )

    def test_29_pii_ipv4_mac_ipv6_rejected_without_false_positives(self):
        # Negative false-positive guard on legitimate receipt values.
        doc_clean = make_amd_passing_receipt_with_sub_runs()
        doc_clean["provenance"]["kernel"] = "5.14.0-570.el9.x86_64"
        doc_clean["provenance"]["timestamp_jst"] = "2026-12-25T23:30:00+09:00"
        doc_clean["hardware_driver"]["driver_version"] = "amdgpu (kernel 5.14.0) / Mesa 24.2.8"
        doc_clean["hardware_driver"]["pci_vendor_device"] = "1002:744c"
        doc_clean["phases"]["read_only_telemetry"]["notes"] = (
            "Verified kernel 5.14.0-570.el9, Mesa 24.2.8, driver 570.124.06, "
            "at 23:30:00+09:00 for 1002:744c and 10de:2684 (accept.rs:209-214)."
        )
        self.assertEqual(checker.validate_receipt(doc_clean, local_hostname=None), [])

        leaks = (
            ("192.168.1.42", "PII_LEAK: ipv4"),
            ("10.0.0.1", "PII_LEAK: ipv4"),
            ("aa:bb:cc:dd:ee:ff", "PII_LEAK: mac"),
            ("00:1A:2B:3C:4D:5E", "PII_LEAK: mac"),
            ("fe80::1", "PII_LEAK: ipv6"),
            ("2001:db8::1", "PII_LEAK: ipv6"),
            ("::1", "PII_LEAK: ipv6"),
            ("2001:0db8:85a3:0000:0000:8a2e:0370:7334", "PII_LEAK: ipv6"),
            ("::ffff:192.0.2.1", "PII_LEAK: ipv6"),
            ("fe80::1%eth0", "PII_LEAK: ipv6"),
        )
        for sample, expected in leaks:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["drm_display"]["notes"] = "observed " + sample + "."
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                expected,
            )

    def test_30_pii_private_paths_and_audit_metadata_rejected(self):
        leaks = (
            ("/home/operator/logs/run.json", "PII_LEAK: private_path"),
            ("/home/", "PII_LEAK: private_path"),
            ("/root/private/audit.log", "PII_LEAK: private_path"),
            ("/root/", "PII_LEAK: private_path"),
            ("/Users/dev/Desktop/out.json", "PII_LEAK: private_path"),
            ("/Users/", "PII_LEAK: private_path"),
            ("F:\\work\\receipt.json", "PII_LEAK: private_path"),
            ("F:\\", "PII_LEAK: private_path"),
            ("C:/temp/receipt.json", "PII_LEAK: private_path"),
            ("C:/", "PII_LEAK: private_path"),
            ("node=example-host", "PII_LEAK: audit_metadata"),
            ("hostname=example-host", "PII_LEAK: audit_metadata"),
            ("addr=example-addr", "PII_LEAK: audit_metadata"),
            ("terminal=pts/0", "PII_LEAK: audit_metadata"),
            ("auid=1000", "PII_LEAK: audit_metadata"),
        )
        for sample, expected in leaks:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["tuning_read"]["notes"] = "raw " + sample
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                expected,
            )

    # --- 1 Python 3.6 compatibility self-check ---

    def test_31_python36_compatibility_self_check(self):
        checker_src = CHECKER_PATH.read_text(encoding="utf-8")
        forbidden_tokens = (
            "fromisoformat",
            "capture_output",
            "text=True",
            "from __future__ import annotations",
            "dataclasses",
            ":=",
            "removeprefix",
            "removesuffix",
        )
        for token in forbidden_tokens:
            self.assertNotIn(
                token,
                checker_src,
                "Python 3.7+ construct {!r} found in {}".format(token, CHECKER_PATH.name),
            )

        # AST inspection across both checker script and test suite.
        for path in (CHECKER_PATH, TEST_PATH):
            src = path.read_text(encoding="utf-8")
            tree = ast.parse(src, filename=str(path))
            for node in ast.walk(tree):
                if isinstance(node, ast.ImportFrom) and node.module == "__future__":
                    for alias in node.names:
                        self.assertNotEqual(
                            alias.name,
                            "annotations",
                            "from __future__ import annotations is forbidden in {}".format(path.name),
                        )
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        self.assertNotEqual(alias.name, "dataclasses")
                if isinstance(node, ast.ImportFrom) and node.module == "dataclasses":
                    self.fail("dataclasses import is forbidden in {}".format(path.name))
                if type(node).__name__ in ("NamedExpr", "Match"):
                    self.fail(
                        "Python 3.8+ syntax {} is forbidden in {}".format(
                            type(node).__name__, path.name
                        )
                    )
                if isinstance(node, ast.arguments) and getattr(node, "posonlyargs", None):
                    self.fail("positional-only args are forbidden in {}".format(path.name))
                if isinstance(node, ast.Attribute) and node.attr in (
                    "fromisoformat",
                    "removeprefix",
                    "removesuffix",
                ):
                    self.fail(
                        "Python 3.7+ attribute .{} is forbidden in {}".format(
                            node.attr, path.name
                        )
                    )
                if isinstance(node, ast.Call):
                    for kw in node.keywords:
                        if kw.arg in ("capture_output", "text"):
                            self.fail(
                                "Python 3.7+ keyword argument {}= is forbidden in {}".format(
                                    kw.arg, path.name
                                )
                            )
                # Reject PEP 585 builtin generic annotations (e.g. list[str]) and PEP 604 unions.
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    annots = []
                    if node.returns is not None:
                        annots.append(node.returns)
                    for arg in node.args.args + node.args.kwonlyargs:
                        if arg.annotation is not None:
                            annots.append(arg.annotation)
                    for ann in annots:
                        for sub in ast.walk(ann):
                            if isinstance(sub, ast.Subscript) and isinstance(sub.value, ast.Name):
                                self.assertNotIn(
                                    sub.value.id,
                                    ("list", "dict", "tuple", "set", "frozenset", "type"),
                                    "PEP 585 annotation forbidden in {}".format(path.name),
                                )
                            if isinstance(sub, ast.BinOp) and isinstance(sub.op, ast.BitOr):
                                self.fail("PEP 604 union annotation forbidden in {}".format(path.name))

    # --- Additional input-hardening and PII-boundary regression tests ---

    def test_32_unhashable_values_in_enum_fields_no_typeerror(self):
        mutations = (
            (lambda d, v: d.__setitem__("baseline_policy", v), "baseline_policy must be"),
            (lambda d, v: d["provenance"].__setitem__("package_kind", v), "provenance.package_kind"),
            (lambda d, v: d["provenance"].__setitem__("operator_role", v), "provenance.operator_role"),
            (lambda d, v: d["provenance"].__setitem__("selinux_mode", v), "provenance.selinux_mode"),
            (lambda d, v: d["hardware_driver"].__setitem__("vendor", v), "hardware_driver.vendor"),
            (
                lambda d, v: d["hardware_driver"].__setitem__("kernel_module_flavor", v),
                "hardware_driver.kernel_module_flavor",
            ),
            (
                lambda d, v: d["hardware_driver"].__setitem__("nvidia_drm_modeset", v),
                "hardware_driver.nvidia_drm_modeset",
            ),
            (
                lambda d, v: d["phases"]["drm_display"].__setitem__("status", v),
                "drm_display: invalid status",
            ),
            (
                lambda d, v: d["phases"]["vulkan_vram_stress"]["metrics"].__setitem__("backend", v),
                "invalid metrics.backend",
            ),
            (
                lambda d, v: d["phases"]["vulkan_vram_stress"]["metrics"].__setitem__(
                    "termination_reason", v
                ),
                "invalid metrics.termination_reason",
            ),
            (
                lambda d, v: d["phases"]["vulkan_vram_stress"]["metrics"].__setitem__(
                    "measurement_time_basis", v
                ),
                "invalid metrics.measurement_time_basis",
            ),
        )
        for bad_val in ([], {}):
            for mutate, expected in mutations:
                doc = make_nvidia_enforcing_passing_receipt()
                mutate(doc, bad_val)
                self.assert_errors_contain(
                    checker.validate_receipt(doc, local_hostname=None),
                    expected,
                )

            doc_amd = make_amd_passing_receipt_with_sub_runs()
            doc_amd["unexecuted_items"][0]["reason"] = bad_val
            self.assert_errors_contain(
                checker.validate_receipt(doc_amd, local_hostname=None),
                "unexecuted_items[0].reason invalid",
            )

            doc_sr = make_amd_passing_receipt_with_sub_runs()
            doc_sr["phases"]["vulkan_vram_stress"]["metrics"]["sub_runs"][0][
                "termination_reason"
            ] = bad_val
            self.assert_errors_contain(
                checker.validate_receipt(doc_sr, local_hostname=None),
                "metrics.sub_runs[0].termination_reason is invalid",
            )

        # CLI must exit cleanly with zero Traceback on unhashable values.
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "unhashable.json"
            doc = make_nvidia_enforcing_passing_receipt()
            doc["baseline_policy"] = []
            doc["phases"]["drm_display"]["status"] = {}
            p.write_text(json.dumps(doc), encoding="utf-8")
            res = run_cli([p], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res.returncode, 0)
            self.assertNotIn("Traceback", res.stderr)
            self.assertNotIn("TypeError", res.stderr)
            self.assertIn("RECEIPT VALIDATION FAILED:", res.stderr)

    def test_33_json_nan_infinity_and_duplicate_keys_rejected(self):
        # Programmatic validate_receipt rejects non-finite floats anywhere in doc.
        for bad_float in (float("nan"), float("inf"), float("-inf")):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["read_only_telemetry"]["metrics"]["extra"]["readings_ok"] = bad_float
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "non-finite float",
            )

        with tempfile.TemporaryDirectory() as tmp:
            # RFC 8259 non-standard constants rejected on file load.
            for token in ("NaN", "Infinity", "-Infinity"):
                raw = json.dumps(make_nvidia_enforcing_passing_receipt()).replace(
                    '"readings_ok": 18', '"readings_ok": ' + token, 1
                )
                p = Path(tmp) / ("const-" + token.replace("-", "neg") + ".json")
                p.write_text(raw, encoding="utf-8")
                res = run_cli([p], extra_args=("--no-local-hostname",))
                self.assertNotEqual(res.returncode, 0)
                self.assertNotIn("Traceback", res.stderr)
                self.assertIn("non-standard JSON constant", res.stderr)

            # Duplicate JSON key hiding PII rejected on file load.
            base = json.dumps(make_nvidia_enforcing_passing_receipt())
            dup = base.replace(
                '"notes": "NVML read-only telemetry verified."',
                '"notes": "192.168.1.99 GPU-550e8400-e29b-41d4-a716-446655440000", '
                '"notes": "NVML read-only telemetry verified."',
                1,
            )
            p_dup = Path(tmp) / "dup-keys.json"
            p_dup.write_text(dup, encoding="utf-8")
            res_dup = run_cli([p_dup], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res_dup.returncode, 0)
            self.assertNotIn("Traceback", res_dup.stderr)
            self.assertIn("duplicate JSON object key", res_dup.stderr)

    def test_34_deeply_nested_json_no_recursion_error(self):
        # Programmatic validate_receipt with depth-200 nested dict rejects cleanly.
        doc = make_nvidia_enforcing_passing_receipt()
        nested = "leaf"
        for _ in range(200):
            nested = {"k": nested}
        doc["phases"]["read_only_telemetry"]["metrics"]["extra"]["deep"] = nested
        self.assert_errors_contain(
            checker.validate_receipt(doc, local_hostname=None),
            "maximum nesting depth",
        )

        # File with depth-1200 JSON array inside metrics.extra exits cleanly with zero Traceback.
        with tempfile.TemporaryDirectory() as tmp:
            raw = json.dumps(make_nvidia_enforcing_passing_receipt()).replace(
                '"readings_ok": 18',
                '"readings_ok": 18, "deep": ' + ("[" * 1200) + "0" + ("]" * 1200),
                1,
            )
            p = Path(tmp) / "deep-1200.json"
            p.write_text(raw, encoding="utf-8")
            res = run_cli([p], extra_args=("--no-local-hostname",))
            self.assertNotEqual(res.returncode, 0)
            self.assertNotIn("Traceback", res.stderr)
            self.assertIn("RECEIPT VALIDATION FAILED:", res.stderr)

    def test_35_pii_boundary_bypasses_and_fqdn_short_hostname(self):
        bypasses = (
            ("id_GPU-550e8400-e29b-41d4-a716-446655440000", "PII_LEAK: gpu_uuid"),
            ("uuid_550e8400-e29b-41d4-a716-446655440000", "PII_LEAK: uuid"),
            ("550e8400-e29b-41d4-a716-446655440000_tag", "PII_LEAK: uuid"),
            ("gpu_0000:01:00.0", "PII_LEAK: pci_bdf"),
            ("0000:01:00.0_card0", "PII_LEAK: pci_bdf"),
            ("ip:fe80::1", "PII_LEAK: ipv6"),
            ("ipv6:2001:db8::1", "PII_LEAK: ipv6"),
            ("fe80::1: unreachable", "PII_LEAK: ipv6"),
            ("id_fe80::1", "PII_LEAK: ipv6"),
            ("/users/alice/logs/out.json", "PII_LEAK: private_path"),
            ("/USERS/BOB/file", "PII_LEAK: private_path"),
            ("saved under (/home) dir", "PII_LEAK: private_path"),
            ("checked /root.", "PII_LEAK: private_path"),
        )
        for sample, expected in bypasses:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["drm_display"]["notes"] = sample
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                expected,
            )

        # FQDN local_hostname catches both full FQDN and short first label.
        for leaked in (
            "Captured on mybox.corp.example.",
            "Captured on mybox.",
            "Captured on MYBOX",
            "tag_mybox_01",
        ):
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["drm_display"]["notes"] = leaked
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname="mybox.corp.example"),
                "PII_LEAK: local hostname detected",
            )

        # Generic short prefix does not false-positive on normal schema fields,
        # while full FQDN is still caught.
        clean_doc = make_nvidia_enforcing_passing_receipt()
        self.assertEqual(
            checker.validate_receipt(clean_doc, local_hostname="gpu.corp.example"),
            [],
        )
        clean_doc["phases"]["drm_display"]["notes"] = "host gpu.corp.example"
        self.assert_errors_contain(
            checker.validate_receipt(clean_doc, local_hostname="gpu.corp.example"),
            "PII_LEAK: local hostname detected",
        )

    def test_36_stress_cancel_hardened_and_unicode_digits_rejected(self):
        cancel_cases = (
            ("metrics", "backend", "simulator", "backend must be vulkan_hardware"),
            ("metrics", "backend", "vulkan_software", "backend must be vulkan_hardware"),
            ("metrics", "backend", None, "backend must be vulkan_hardware"),
            ("metrics", "data_errors", 1, "data_errors must be strict int 0"),
            ("metrics", "data_errors", False, "metrics.data_errors must be a non-negative int or null"),
            ("audit", "avc_denied", 1, "Enforcing avc_denied must be strict int 0"),
            ("audit", "avc_denied", None, "Enforcing avc_denied must be strict int 0"),
            ("audit", "audit_lost", 1, "Enforcing audit_lost must be strict int 0"),
            (
                "audit",
                "observed_blockers",
                ["selinux_user_avc:isgd_t->isg_compute_unit_t:service:start"],
                "selinux_user_avc:*",
            ),
        )
        for section, field, val, fragment in cancel_cases:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["stress_cancel"][section][field] = val
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                fragment,
            )

        # Fullwidth Unicode digits must be rejected in JST timestamps.
        fw_ts = "\uff12\uff10\uff12\uff16-12-26T10:30:00+09:00"
        doc_prov = make_nvidia_enforcing_passing_receipt()
        doc_prov["provenance"]["timestamp_jst"] = fw_ts
        self.assert_errors_contain(
            checker.validate_receipt(doc_prov, local_hostname=None),
            "provenance.timestamp_jst",
        )
        doc_aud = make_nvidia_enforcing_passing_receipt()
        doc_aud["phases"]["read_only_telemetry"]["audit"]["window_start_jst"] = fw_ts
        self.assert_errors_contain(
            checker.validate_receipt(doc_aud, local_hostname=None),
            "audit.window_start_jst",
        )

    def test_37_version_string_false_positive_guards_and_redos_safety(self):
        # Legitimate kernel / Mesa / Vulkan versions must not trigger ipv4 false positives.
        for kernel_ver, note in (
            ("5.14.0-570.el9.x86_64", "Vulkan 1.3.281.0 with Mesa 24.2.8"),
            ("6.8.0-49-generic", "Vulkan 1.3.250.0 on Ubuntu 24.04"),
            ("6.8.0.49-generic", "Kernel 6.8.0.49-generic baseline"),
        ):
            doc = make_amd_passing_receipt_with_sub_runs()
            doc["provenance"]["kernel"] = kernel_ver
            doc["phases"]["read_only_telemetry"]["notes"] = note
            self.assertEqual(checker.validate_receipt(doc, local_hostname=None), [])

        # Real IPv4 leaks must still be caught even alongside version strings or dashes.
        for leak in (
            "10.0.0.1-generic",
            "6.8.0.49",
            "Vulkan 192.168.1.42",
            "6.8.0.49-generic 192.168.1.42",
        ):
            doc = make_amd_passing_receipt_with_sub_runs()
            doc["phases"]["read_only_telemetry"]["notes"] = leak
            self.assert_errors_contain(
                checker.validate_receipt(doc, local_hostname=None),
                "PII_LEAK: ipv4",
            )

        # ReDoS guard: 50KB pathological strings must finish quickly.
        evil_inputs = (
            "0:" * 25000,
            ":" * 50000,
            "fe80:" * 10000 + "z",
            "1." * 25000,
        )
        start = time.monotonic()
        for payload in evil_inputs:
            doc = make_nvidia_enforcing_passing_receipt()
            doc["phases"]["read_only_telemetry"]["notes"] = payload
            checker.validate_receipt(doc, local_hostname=None)
        elapsed = time.monotonic() - start
        self.assertLess(elapsed, 1.0, "PII scan took unexpectedly long: {:.3f}s".format(elapsed))


if __name__ == "__main__":
    unittest.main()
