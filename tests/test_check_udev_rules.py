#!/usr/bin/env python3
"""Mutation test suite for scripts/check-udev-rules.py."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
CHECKER = REPO_ROOT / "scripts" / "check-udev-rules.py"
RULES_FILE = REPO_ROOT / "packaging" / "udev" / "70-isg.rules"


def run_checker(rules_path):
    return subprocess.run(
        [sys.executable, "-B", str(CHECKER), str(rules_path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
    )


def copy_rules(tmp_dir):
    dst = Path(tmp_dir) / "70-isg.rules"
    shutil.copy2(str(RULES_FILE), str(dst))
    return dst


class CheckUdevRulesTest(unittest.TestCase):
    def assert_rejects(self, rules_path, expected_fragment):
        res = run_checker(rules_path)
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        self.assertNotEqual(res.returncode, 0, "expected failure, got pass:\n" + combined)
        self.assertIn(expected_fragment, combined)

    def test_intact_repo_rules_pass(self):
        res = run_checker(RULES_FILE)
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

    def test_both_class_glob_styles_pass(self):
        variants = (
            'SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x03*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"\n'
            'SUBSYSTEM=="pci", ATTR{vendor}=="0x1002", ATTR{class}=="0x03*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"\n',
            'SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x0300*|0x0302*|0x0380*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"\n'
            'SUBSYSTEM=="pci", ATTR{vendor}=="0x1002", ATTR{class}=="0x0300*|0x0302*|0x0380*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"\n',
        )
        hid_tail = (
            'SUBSYSTEM=="hidraw", ENV{ISG_PASSIVE_HID}=="1", TAG-="uaccess", OWNER="root", MODE="0440"\n'
            'SUBSYSTEM=="hidraw", ENV{ISG_PASSIVE_HID}=="1", TEST=="/usr/share/selinux/packages/isg.pp", '
            'SECLABEL{selinux}="system_u:object_r:isg_plugin_hid_device_t:s0"\n'
        )
        for pci_head in variants:
            with tempfile.TemporaryDirectory() as tmp:
                dst = Path(tmp) / "70-isg.rules"
                dst.write_text(pci_head + hid_tail, encoding="utf-8")
                res = run_checker(dst)
                self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

    def test_missing_amd_vendor_rule_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            lines = [ln for ln in dst.read_text(encoding="utf-8").splitlines() if "0x1002" not in ln]
            dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
            self.assert_rejects(dst, "0x1002")

    def test_missing_nvidia_vendor_rule_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            lines = [ln for ln in dst.read_text(encoding="utf-8").splitlines() if "0x10de" not in ln]
            dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
            self.assert_rejects(dst, "0x10de")

    def test_missing_accelerator_class_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            self.assertIn("|0x12*", text)
            dst.write_text(text.replace("|0x12*", ""), encoding="utf-8")
            self.assert_rejects(dst, "0x120000")

    def test_matching_intel_gpu_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            text += 'SUBSYSTEM=="pci", ATTR{vendor}=="0x8086", ATTR{class}=="0x03*", ENV{ISG_GPU_CANDIDATE}="1"\n'
            dst.write_text(text, encoding="utf-8")
            self.assert_rejects(dst, "0x8086")

    def test_matching_hdmi_audio_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            text += 'SUBSYSTEM=="pci", ATTR{vendor}=="0x1002", ATTR{class}=="0x0403*", ENV{ISG_GPU_CANDIDATE}="1"\n'
            dst.write_text(text, encoding="utf-8")
            self.assert_rejects(dst, "0x040300")

    def test_matching_usb_controller_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            text += 'SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x0c03*", ENV{ISG_GPU_CANDIDATE}="1"\n'
            dst.write_text(text, encoding="utf-8")
            self.assert_rejects(dst, "0x0c0330")

    def test_forbidden_pci_permissions_fail(self):
        bad_clauses = (
            'MODE="0666"',
            'OWNER="isg-compute"',
            'GROUP="render"',
            'TAG+="uaccess"',
            'RUN+="/usr/bin/true"',
        )
        for clause in bad_clauses:
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_rules(tmp)
                lines = dst.read_text(encoding="utf-8").splitlines()
                mutated = []
                patched = False
                for ln in lines:
                    if not patched and 'SUBSYSTEM=="pci"' in ln:
                        mutated.append(ln + ", " + clause)
                        patched = True
                    else:
                        mutated.append(ln)
                self.assertTrue(patched)
                dst.write_text("\n".join(mutated) + "\n", encoding="utf-8")
                self.assert_rejects(dst, "forbidden PCI assignment")

    def test_forbidden_hidraw_run_and_group_fail(self):
        bad_clauses = (
            'RUN+="/bin/sh -c id"',
            'RUN{program}+="/usr/bin/true"',
            'RUN="/usr/bin/true"',
            'GROUP="video"',
            'GROUP:="isg-compute"',
        )
        for clause in bad_clauses:
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_rules(tmp)
                lines = dst.read_text(encoding="utf-8").splitlines()
                mutated = []
                patched = False
                for ln in lines:
                    if not patched and 'SUBSYSTEM=="hidraw"' in ln:
                        mutated.append(ln + ", " + clause)
                        patched = True
                    else:
                        mutated.append(ln)
                self.assertTrue(patched)
                dst.write_text("\n".join(mutated) + "\n", encoding="utf-8")
                self.assert_rejects(dst, "forbidden hidraw assignment")

    def test_missing_or_weakened_hid_rules_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            lines = [ln for ln in dst.read_text(encoding="utf-8").splitlines() if "hidraw" not in ln]
            dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
            self.assert_rejects(dst, "passive HID")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            self.assertIn('MODE="0440"', text)
            dst.write_text(text.replace('MODE="0440"', 'MODE="0660"', 1), encoding="utf-8")
            self.assert_rejects(dst, "0440")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            self.assertIn('TAG-="uaccess", ', text)
            dst.write_text(text.replace('TAG-="uaccess", ', "", 1), encoding="utf-8")
            self.assert_rejects(dst, "passive HID")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            lines = [ln for ln in dst.read_text(encoding="utf-8").splitlines() if "SECLABEL" not in ln]
            dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
            self.assert_rejects(dst, "SELinux label")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_rules(tmp)
            text = dst.read_text(encoding="utf-8")
            dst.write_text(text.replace('ENV{ISG_PASSIVE_HID}=="1", ', ""), encoding="utf-8")
            self.assert_rejects(dst, "without ISG_PASSIVE_HID=1")


if __name__ == "__main__":
    unittest.main()
