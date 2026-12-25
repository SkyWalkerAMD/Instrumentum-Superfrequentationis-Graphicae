#!/usr/bin/env python3
"""Mutation test suite for scripts/check-systemd-units.py."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
CHECKER = REPO_ROOT / "scripts" / "check-systemd-units.py"
SYSTEMD_DIR = REPO_ROOT / "packaging" / "systemd"
VIDEO_DROPIN = SYSTEMD_DIR / "compute-video-group.conf"


def run_checker(systemd_dir, video_dropin=None, extra_args=()):
    cmd = [sys.executable, "-B", str(CHECKER), str(systemd_dir)]
    if video_dropin is not None:
        cmd.extend(["--video-dropin", str(video_dropin)])
    cmd.extend(extra_args)
    return subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
    )


def copy_units(tmp_dir):
    dst = Path(tmp_dir) / "systemd"
    dst.mkdir()
    for name in ("isg-compute@.service", "isg-compute.socket", "compute-video-group.conf"):
        shutil.copy2(str(SYSTEMD_DIR / name), str(dst / name))
    return dst


def replace_once(path, old, new):
    content = path.read_text(encoding="utf-8")
    if old not in content:
        raise AssertionError("expected substring {!r} in {}".format(old, path))
    path.write_text(content.replace(old, new, 1), encoding="utf-8")


class CheckSystemdUnitsTest(unittest.TestCase):
    def assert_rejects(self, systemd_dir, expected_fragment, video_dropin=None, extra_args=()):
        res = run_checker(systemd_dir, video_dropin=video_dropin, extra_args=extra_args)
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        self.assertNotEqual(res.returncode, 0, "expected failure, got pass:\n" + combined)
        self.assertIn(expected_fragment, combined)

    def test_intact_repo_units_and_dropin_pass(self):
        res_with = run_checker(SYSTEMD_DIR, video_dropin=VIDEO_DROPIN)
        self.assertEqual(res_with.returncode, 0, res_with.stderr + res_with.stdout)
        res_without = run_checker(SYSTEMD_DIR)
        self.assertEqual(res_without.returncode, 0, res_without.stderr + res_without.stdout)

    def test_missing_inaccessible_path_fails(self):
        for target in ("-/run/isg", "-/run/isg-compute", "-/run/isg-sim", "-/run/dbus"):
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                svc = dst / "isg-compute@.service"
                text = svc.read_text(encoding="utf-8")
                mutated = text.replace(" " + target, "") if (" " + target) in text else text.replace(target + " ", "")
                self.assertNotEqual(mutated, text)
                svc.write_text(mutated, encoding="utf-8")
                self.assert_rejects(dst, target, video_dropin=dst / "compute-video-group.conf")

    def test_inaccessible_path_without_dash_prefix_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(dst / "isg-compute@.service", "-/run/isg-sim", "/run/isg-sim")
            self.assert_rejects(dst, "leading '-'", video_dropin=dst / "compute-video-group.conf")

    def test_trailing_inaccessible_paths_reset_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            svc = dst / "isg-compute@.service"
            svc.write_text(svc.read_text(encoding="utf-8") + "\nInaccessiblePaths=\n", encoding="utf-8")
            self.assert_rejects(dst, "InaccessiblePaths", video_dropin=dst / "compute-video-group.conf")

    def test_temporary_filesystem_rw_or_bare_fails(self):
        for bad in ("TemporaryFileSystem=/run:rw", "TemporaryFileSystem=/run"):
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                replace_once(dst / "isg-compute@.service", "TemporaryFileSystem=/run:ro", bad)
                self.assert_rejects(dst, "TemporaryFileSystem", video_dropin=dst / "compute-video-group.conf")

    def test_private_network_and_devices_and_mdwe_fail_when_disabled(self):
        for directive in ("PrivateNetwork", "PrivateDevices", "MemoryDenyWriteExecute"):
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                replace_once(dst / "isg-compute@.service", directive + "=yes", directive + "=no")
                self.assert_rejects(dst, directive, video_dropin=dst / "compute-video-group.conf")

    def test_missing_shader_disk_cache_env_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(dst / "isg-compute@.service", "__GL_SHADER_DISK_CACHE=0", "")
            self.assert_rejects(dst, "__GL_SHADER_DISK_CACHE=0", video_dropin=dst / "compute-video-group.conf")

    def test_missing_accounting_directives_fail(self):
        for directive in ("MemoryAccounting", "TasksAccounting", "CPUAccounting"):
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                replace_once(dst / "isg-compute@.service", directive + "=yes", directive + "=no")
                self.assert_rejects(dst, directive, video_dropin=dst / "compute-video-group.conf")

    def test_supplementary_groups_video_in_base_unit_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(
                dst / "isg-compute@.service",
                "SupplementaryGroups=render",
                "SupplementaryGroups=render video",
            )
            self.assert_rejects(dst, "SupplementaryGroups", video_dropin=dst / "compute-video-group.conf")

    def test_forbidden_bind_paths_and_device_allow_fail(self):
        bad_lines = (
            "BindPaths=-/dev/nvidiactl\n",
            "BindPaths=-/dev/dri/card0\n",
            "BindPaths=-/dev/kfd\n",
            "DeviceAllow=/dev/nvidiactl rw\n",
            "DeviceAllow=/dev/dri/card0 rw\n",
            "DeviceAllow=/dev/kfd rw\n",
            "DeviceAllow=/dev/mem rw\n",
            "DeviceAllow=/dev/port rw\n",
        )
        for line in bad_lines:
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                svc = dst / "isg-compute@.service"
                svc.write_text(svc.read_text(encoding="utf-8") + "\n" + line, encoding="utf-8")
                self.assert_rejects(dst, "forbidden", video_dropin=dst / "compute-video-group.conf")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(dst / "isg-compute@.service", "BindPaths=-/dev/dri/renderD191\n", "")
            self.assert_rejects(dst, "BindPaths", video_dropin=dst / "compute-video-group.conf")

    def test_syscall_filter_debug_and_kcmp_ordering(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(
                dst / "isg-compute@.service",
                "SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug",
                "SystemCallFilter=~@mount @module @raw-io @reboot @swap",
            )
            self.assert_rejects(dst, "@debug", video_dropin=dst / "compute-video-group.conf")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(
                dst / "isg-compute@.service",
                "SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug",
                "SystemCallFilter=kcmp\nSystemCallFilter=~@mount @module @raw-io @reboot @swap @debug",
            )
            self.assert_rejects(dst, "kcmp", video_dropin=dst / "compute-video-group.conf")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(
                dst / "isg-compute@.service",
                "SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug",
                "SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug\nSystemCallFilter=kcmp",
            )
            res = run_checker(dst, video_dropin=dst / "compute-video-group.conf")
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

    def test_socket_modes_fail_when_relaxed(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(dst / "isg-compute.socket", "DirectoryMode=0700", "DirectoryMode=0755")
            self.assert_rejects(dst, "DirectoryMode", video_dropin=dst / "compute-video-group.conf")

        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(dst / "isg-compute.socket", "SocketMode=0600", "SocketMode=0660")
            self.assert_rejects(dst, "SocketMode", video_dropin=dst / "compute-video-group.conf")

    def test_video_dropin_mutations_fail(self):
        mutations = (
            ("[Service]\nSupplementaryGroups=\nSupplementaryGroups=video\n", "reset"),
            ("[Service]\nSupplementaryGroups=video\nBindPaths=-/dev/nvidiactl\n", "BindPaths"),
            ("[Service]\nSupplementaryGroups=video\nDeviceAllow=/dev/nvidiactl rw\n", "DeviceAllow"),
            ("[Service]\nSupplementaryGroups=video\nExecStart=/bin/sh\n", "ExecStart"),
            ("[Service]\nSupplementaryGroups=video\nUser=root\n", "User"),
            ("[Service]\nSupplementaryGroups=video\nGroup=root\n", "Group"),
            ("[Unit]\nDescription=bad\n[Service]\nSupplementaryGroups=video\n", "ONLY [Service]"),
            ("[Service]\nSupplementaryGroups=render video\n", "SupplementaryGroups"),
        )
        for content, fragment in mutations:
            with tempfile.TemporaryDirectory() as tmp:
                dst = copy_units(tmp)
                dropin = dst / "compute-video-group.conf"
                dropin.write_text(content, encoding="utf-8")
                self.assert_rejects(dst, fragment, video_dropin=dropin)

    def test_nonempty_capabilities_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            dst = copy_units(tmp)
            replace_once(
                dst / "isg-compute@.service",
                "CapabilityBoundingSet=\n",
                "CapabilityBoundingSet=CAP_SYS_ADMIN\n",
            )
            self.assert_rejects(dst, "CapabilityBoundingSet", video_dropin=dst / "compute-video-group.conf")


if __name__ == "__main__":
    unittest.main()
