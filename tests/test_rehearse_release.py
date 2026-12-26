#!/usr/bin/env python3
"""Unit and mutation test suite for scripts/rehearse-release.py and scripts/rehearse-v04.py."""

import argparse
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[1]
REHEARSE_RELEASE = REPO_ROOT / "scripts" / "rehearse-release.py"
REHEARSE_V04 = REPO_ROOT / "scripts" / "rehearse-v04.py"

ELF_X86_64_DYN = b"\x7fELF\x02\x01\x01" + (b"\x00" * 9) + b"\x03\x00\x3e\x00"
ELF_X86_64_EXEC = b"\x7fELF\x02\x01\x01" + (b"\x00" * 9) + b"\x02\x00\x3e\x00"
ELF_AARCH64_DYN = b"\x7fELF\x02\x01\x01" + (b"\x00" * 9) + b"\x03\x00\xb7\x00"
RPM_MAGIC = b"\xed\xab\xee\xdb"
DEB_MAGIC = b"!<arch>\n"
BINARIES = ("isgd", "isgctl", "isg-sim", "isg-gui", "isg-compute-worker")
DUMMY_CTL_SHA256 = "a" * 64


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, str(path))
    if spec is None or spec.loader is None:
        raise ImportError("cannot load " + str(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def run_cli(script_path, *args):
    return subprocess.run(
        [sys.executable, "-B", str(script_path)] + [str(a) for a in args],
        cwd=str(REPO_ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
    )


def pair_names(kind, version, labelled=True):
    if kind == "rpm":
        suffix = "-{}-1.el8.x86_64.rpm".format(version)
    else:
        suffix = "_{}-1_{}amd64.deb".format(version, "ubuntu24.04_" if labelled else "")
    return ("isg" + suffix, "isg-gui" + suffix)


def build_synthetic_fixture(root, candidate_version, baseline_version,
                            labelled_candidate_deb=True,
                            include_rpm=True,
                            include_deb=True,
                            include_scope_bin=False):
    root = Path(root)
    root.mkdir(parents=True, exist_ok=True)
    bundle_dir = root / "bundle"
    rpm_dir = root / "rpm"
    deb_dir = root / "deb"
    baseline_dir = root / "baseline"
    bundle_dir.mkdir()
    rpm_dir.mkdir()
    deb_dir.mkdir()
    baseline_dir.mkdir()

    # Build release bundle: 5 valid x86-64 ELFs + BUILD-INFO + 6-line LF SHA256SUMS.
    bundle_lines = []
    for idx, name in enumerate(BINARIES):
        header = ELF_X86_64_DYN if idx % 2 == 0 else ELF_X86_64_EXEC
        payload = header + ("bundle-{}-{}".format(candidate_version, name)).encode("ascii")
        (bundle_dir / name).write_bytes(payload)
        bundle_lines.append("{}  {}\n".format(sha256_bytes(payload), name))
    build_info = "format=2\nversion={}\n".format(candidate_version).encode("ascii")
    (bundle_dir / "BUILD-INFO").write_bytes(build_info)
    bundle_lines.append("{}  BUILD-INFO\n".format(sha256_bytes(build_info)))
    (bundle_dir / "SHA256SUMS").write_bytes("".join(bundle_lines).encode("ascii"))

    # Build baseline packages and SHA256SUMS.
    baseline_lines = []
    if include_rpm:
        for name in pair_names("rpm", baseline_version):
            payload = RPM_MAGIC + ("base-rpm-{}-{}".format(baseline_version, name)).encode("ascii")
            (baseline_dir / name).write_bytes(payload)
            baseline_lines.append("{}  {}\n".format(sha256_bytes(payload), name))
    if include_deb:
        for name in pair_names("deb", baseline_version, labelled=True):
            payload = DEB_MAGIC + ("base-deb-{}-{}".format(baseline_version, name)).encode("ascii")
            (baseline_dir / name).write_bytes(payload)
            baseline_lines.append("{}  {}\n".format(sha256_bytes(payload), name))
    baseline_manifest = "".join(baseline_lines).encode("ascii")
    (baseline_dir / "SHA256SUMS").write_bytes(baseline_manifest)
    baseline_manifest_sha = sha256_bytes(baseline_manifest)

    # Build candidate packages.
    if include_rpm:
        for name in pair_names("rpm", candidate_version):
            payload = RPM_MAGIC + ("cand-rpm-{}-{}".format(candidate_version, name)).encode("ascii")
            (rpm_dir / name).write_bytes(payload)
    if include_deb:
        for name in pair_names("deb", candidate_version, labelled=labelled_candidate_deb):
            payload = DEB_MAGIC + ("cand-deb-{}-{}".format(candidate_version, name)).encode("ascii")
            (deb_dir / name).write_bytes(payload)

    scope_bin = None
    if include_scope_bin:
        scope_bin = root / "isgd-scope-test"
        scope_bin.write_bytes(ELF_X86_64_DYN + b"scope-test-payload")

    return {
        "bundle_dir": bundle_dir,
        "rpm_dir": rpm_dir,
        "deb_dir": deb_dir,
        "baseline_dir": baseline_dir,
        "baseline_sha256": baseline_manifest_sha,
        "scope_bin": scope_bin,
    }


def flip_last_byte(path):
    data = bytearray(path.read_bytes())
    data[-1] ^= 0xFF
    path.write_bytes(bytes(data))


class RehearseReleaseTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.release_mod = load_module("test_isg_rehearse_release", REHEARSE_RELEASE)
        cls.v04_mod = load_module("test_isg_rehearse_v04", REHEARSE_V04)

    def assert_fails(self, res, expected_fragment):
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        self.assertNotEqual(res.returncode, 0, "expected failure, got pass:\n" + combined)
        self.assertIn(expected_fragment, combined)

    def test_known_baselines_and_v04_exports(self):
        known = self.release_mod.KNOWN_BASELINES
        self.assertEqual(
            known["0.3.0"]["sha256sums"],
            "90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0",
        )
        self.assertEqual(
            known["0.3.0"]["ctl_sha256"],
            "30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c",
        )
        self.assertEqual(known["0.3.0"]["ctl_env"], "ISG_V03_CTL")
        self.assertEqual(
            known["0.4.0"]["sha256sums"],
            "6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9",
        )
        self.assertEqual(
            known["0.4.0"]["ctl_sha256"],
            "20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742",
        )
        self.assertEqual(known["0.4.0"]["ctl_env"], "ISG_V04_CTL")
        self.assertEqual(self.v04_mod.BASELINE_SHA256, known["0.3.0"]["sha256sums"])
        self.assertEqual(self.v04_mod.OLD_CTL_SHA256, known["0.3.0"]["ctl_sha256"])

    def test_workspace_version_and_validators(self):
        repo_ver = self.release_mod.workspace_version(REPO_ROOT)
        self.assertIn(repo_ver, ("0.4.0", "0.5.0"))
        with tempfile.TemporaryDirectory() as tmp:
            cargo = Path(tmp) / "Cargo.toml"
            cargo.write_text(
                '[package]\nversion = "9.9.9"\n\n'
                '[workspace.package] # header comment\n'
                '# version = "0.1.0"\n'
                'version = "0.5.0" # inline comment\nedition = "2021"\n',
                encoding="utf-8",
            )
            self.assertEqual(self.release_mod.workspace_version(tmp), "0.5.0")

            cargo.write_text("[workspace.package]\nversion = '0.4.0'\n", encoding="utf-8")
            self.assertEqual(self.release_mod.workspace_version(tmp), "0.4.0")

            cargo.write_text(
                '[workspace.package]\nversion = "0.4.0"\nversion = "0.5.0"\n',
                encoding="utf-8",
            )
            with self.assertRaises(ValueError):
                self.release_mod.workspace_version(tmp)

            cargo.write_text('[workspace]\nresolver = "2"\n', encoding="utf-8")
            with self.assertRaises(ValueError):
                self.release_mod.workspace_version(tmp)

        for good in ("0.3.0", "0.4.0", "0.5.0", "1.2.3~rc1", "0.5.0+build1", "0.5.0.1"):
            self.assertEqual(self.release_mod.validate_version(good), good)
        for bad in ("", "0", "v0.5.0", "0.5.0.*", "../0.5.0", "0.5.0-rc1", "0.5.0\n", "0.5.0 ",
                    "0.5.0.", "0.5.0..", "0.5.0+1.", "0.5.0.a..b", "0.5.0~rc1..2"):
            with self.assertRaises(ValueError):
                self.release_mod.validate_version(bad)

        self.assertEqual(self.release_mod.version_major_minor("0.4.0"), (0, 4))
        self.assertEqual(self.release_mod.version_major_minor("0.5.0"), (0, 5))
        self.assertEqual(self.release_mod.version_major_minor("0.5.0~rc1"), (0, 5))
        self.assertEqual(self.release_mod.version_major_minor("1.2"), (1, 2))

        self.assertEqual(self.release_mod.validate_sha256("0" * 64), "0" * 64)
        for bad_hex in ("", "0" * 63, "0" * 65, "A" * 64, "g" * 64, ("0" * 64) + "\n"):
            with self.assertRaises(ValueError):
                self.release_mod.validate_sha256(bad_hex)

    def test_plan_v04_wrapper_backward_compatible(self):
        res = run_cli(REHEARSE_V04, "--plan")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        out = res.stdout
        self.assertIn("official v0.3.0 -> candidate v0.4.0 -> official v0.3.0", out)
        self.assertIn("Official SHA256SUMS: " + self.v04_mod.BASELINE_SHA256, out)
        self.assertIn("scripts/rehearse-v04.py", out)
        self.assertIn("/staging/v0.4.0/bundle", out)
        self.assertIn("/staging/v0.3.0", out)
        self.assertIn("isg-0.4.0-1.el8.x86_64.rpm", out)
        self.assertIn("isg_0.4.0-1_ubuntu24.04_amd64.deb", out)
        self.assertIn("ISG_V03_CTL", out)
        for target in ("rocky8", "rocky9", "rocky10", "ubuntu24.04"):
            self.assertIn(target, out)

    def test_plan_parameterized_versions_and_options(self):
        res_35 = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.3.0",
        )
        self.assertEqual(res_35.returncode, 0, res_35.stderr + res_35.stdout)
        self.assertIn("official v0.3.0 -> candidate v0.5.0 -> official v0.3.0", res_35.stdout)
        self.assertIn(self.release_mod.KNOWN_BASELINES["0.3.0"]["sha256sums"], res_35.stdout)
        self.assertIn("isg-0.5.0-1.el8.x86_64.rpm", res_35.stdout)
        self.assertIn("isg-0.3.0-1.el8.x86_64.rpm", res_35.stdout)
        self.assertIn("ISG_V03_CTL", res_35.stdout)

        res_45 = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
        )
        self.assertEqual(res_45.returncode, 0, res_45.stderr + res_45.stdout)
        self.assertIn("official v0.4.0 -> candidate v0.5.0 -> official v0.4.0", res_45.stdout)
        self.assertIn(self.release_mod.KNOWN_BASELINES["0.4.0"]["sha256sums"], res_45.stdout)
        self.assertIn("/staging/v0.5.0/bundle", res_45.stdout)
        self.assertIn("/staging/v0.4.0", res_45.stdout)
        self.assertIn("isg-0.5.0-1.el8.x86_64.rpm", res_45.stdout)
        self.assertIn("isg-0.4.0-1.el8.x86_64.rpm", res_45.stdout)
        self.assertIn("isg_0.5.0-1_ubuntu24.04_amd64.deb", res_45.stdout)
        self.assertIn("isg_0.4.0-1_ubuntu24.04_amd64.deb", res_45.stdout)
        self.assertIn("ISG_V04_CTL", res_45.stdout)

        res_single = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
            "--target", "rocky9",
            "--installed-scope-test-bin", "/tmp/isgd-scope-test",
            "--bundle-dir", "/custom/bundle",
            "--out-dir", "/custom/out",
        )
        self.assertEqual(res_single.returncode, 0, res_single.stderr + res_single.stdout)
        self.assertIn("rocky9 (rpm, --enforcing)", res_single.stdout)
        self.assertNotIn("rocky8 (rpm", res_single.stdout)
        self.assertNotIn("ubuntu24.04 (deb", res_single.stdout)
        self.assertIn("--installed-scope-test-bin /tmp/isgd-scope-test", res_single.stdout)
        self.assertIn("ISG_INSTALLED_SCOPE_TEST_BIN=/tmp/isgd-scope-test", res_single.stdout)
        self.assertIn("/custom/bundle", res_single.stdout)
        self.assertIn("--work-dir /custom/out", res_single.stdout)

    def test_preflight_positive_matrix_and_deb_naming(self):
        cases = (
            (REHEARSE_V04, "0.4.0", "0.3.0", True, False, False),
            (REHEARSE_RELEASE, "0.4.0", "0.3.0", True, False, False),
            (REHEARSE_RELEASE, "0.5.0", "0.3.0", True, False, True),
            (REHEARSE_RELEASE, "0.5.0", "0.4.0", True, True, False),
            (REHEARSE_RELEASE, "0.5.0", "0.4.0", False, False, True),
        )
        for script, cand, base, labelled_deb, use_bundle_alias, with_scope in cases:
            with tempfile.TemporaryDirectory() as tmp:
                fx = build_synthetic_fixture(
                    tmp, cand, base,
                    labelled_candidate_deb=labelled_deb,
                    include_scope_bin=with_scope,
                )
                bundle_flag = "--bundle-dir" if use_bundle_alias else "--release-dir"
                args = [
                    "--preflight",
                    "--candidate-version", cand,
                    "--baseline-version", base,
                    "--baseline-sha256", fx["baseline_sha256"],
                    bundle_flag, fx["bundle_dir"],
                    "--rpm-dir", fx["rpm_dir"],
                    "--deb-dir", fx["deb_dir"],
                    "--baseline-dir", fx["baseline_dir"],
                ]
                if with_scope:
                    args.extend(["--installed-scope-test-bin", fx["scope_bin"]])
                res = run_cli(script, *args)
                self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
                self.assertIn("Official v{} SHA256SUMS verified:".format(base), res.stdout)
                self.assertIn("v{} staged".format(cand), res.stdout)
                self.assertIn("Portable preflight complete.", res.stdout)
                if with_scope:
                    self.assertIn("Scope test ELF", res.stdout)

    def test_preflight_single_target_isolation_and_custom_baseline(self):
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0", include_rpm=True, include_deb=False)
            res_rpm = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--target", "rocky8",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", Path(tmp) / "missing-deb-dir",
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assertEqual(res_rpm.returncode, 0, res_rpm.stderr + res_rpm.stdout)

        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.1", include_rpm=False, include_deb=True)
            res_deb = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--target", "ubuntu24.04",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.1",
                "--baseline-sha256", fx["baseline_sha256"],
                "--old-ctl-sha256", DUMMY_CTL_SHA256,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", Path(tmp) / "missing-rpm-dir",
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assertEqual(res_deb.returncode, 0, res_deb.stderr + res_deb.stdout)

    def test_preflight_rejects_corrupted_baseline_and_release_bytes(self):
        # 1. Default pinned baseline digest rejects synthetic SHA256SUMS.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "official v0.4.0 SHA256SUMS digest mismatch")

        # 2. Corrupted baseline SHA256SUMS byte fails explicit hash too.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            flip_last_byte(fx["baseline_dir"] / "SHA256SUMS")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "SHA256SUMS digest mismatch")

        # 3. Flipped byte in baseline package fails manifest check.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            flip_last_byte(fx["baseline_dir"] / "isg-0.4.0-1.el8.x86_64.rpm")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "v0.4.0 file differs from the official manifest")

        # 4. Flipped byte in release ELF and BUILD-INFO fail.
        for mutated in ("isgd", "isg-compute-worker", "BUILD-INFO"):
            with tempfile.TemporaryDirectory() as tmp:
                fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
                flip_last_byte(fx["bundle_dir"] / mutated)
                res = run_cli(
                    REHEARSE_RELEASE, "--preflight",
                    "--candidate-version", "0.5.0",
                    "--baseline-version", "0.4.0",
                    "--baseline-sha256", fx["baseline_sha256"],
                    "--release-dir", fx["bundle_dir"],
                    "--rpm-dir", fx["rpm_dir"],
                    "--deb-dir", fx["deb_dir"],
                    "--baseline-dir", fx["baseline_dir"],
                )
                self.assert_fails(res, "release SHA256SUMS entry differs for " + mutated)

    def test_preflight_rejects_non_x86_64_elf_in_bundle_and_scope_bin(self):
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            # Replace isgctl with a valid AArch64 ELF and update SHA256SUMS so only ELF check catches it.
            bad_elf = ELF_AARCH64_DYN + b"arm64-isgctl"
            (fx["bundle_dir"] / "isgctl").write_bytes(bad_elf)
            lines = []
            for name in BINARIES + ("BUILD-INFO",):
                lines.append("{}  {}\n".format(sha256_bytes((fx["bundle_dir"] / name).read_bytes()), name))
            (fx["bundle_dir"] / "SHA256SUMS").write_bytes("".join(lines).encode("ascii"))
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "expected an x86-64 ELF program: isgctl")

        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0", include_scope_bin=True)
            fx["scope_bin"].write_bytes(ELF_AARCH64_DYN + b"wrong-arch-scope")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
                "--installed-scope-test-bin", fx["scope_bin"],
            )
            self.assert_fails(res, "expected an x86-64 ELF program")

    def test_preflight_rejects_version_mismatch_bad_magic_and_dual_deb(self):
        # 1. 0.4.0 candidate pkgs staged when 0.5.0 requested (both DEB and RPM checked).
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.4.0", "0.3.0")
            res_deb = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.3.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_deb, "isg_0.5.0-1_ubuntu24.04_amd64.deb")
            res_rpm = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--target", "rocky8",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.3.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_rpm, "isg-0.5.0-1.el8.x86_64.rpm")

        # 2. 0.5.0 candidate pkgs staged when 0.4.0 requested (both DEB and RPM checked).
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.3.0")
            res_deb = run_cli(
                REHEARSE_V04, "--preflight",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_deb, "isg_0.4.0-1_ubuntu24.04_amd64.deb")
            res_rpm = run_cli(
                REHEARSE_V04, "--preflight",
                "--target", "rocky8",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_rpm, "isg-0.4.0-1.el8.x86_64.rpm")

        # 3. Corrupted RPM magic.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            (fx["rpm_dir"] / "isg-0.5.0-1.el8.x86_64.rpm").write_bytes(b"NOTRPMDATA")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "invalid rpm archive")

        # 4. Corrupted DEB magic.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            (fx["deb_dir"] / "isg_0.5.0-1_ubuntu24.04_amd64.deb").write_bytes(b"NOTDEBDATA")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "invalid deb archive")

        # 5. Dual labelled + unlabelled DEB ambiguity.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0", labelled_candidate_deb=True)
            for name in pair_names("deb", "0.5.0", labelled=False):
                (fx["deb_dir"] / name).write_bytes(DEB_MAGIC + b"duplicate-deb")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "stage one Ubuntu 24.04 pair")

    def test_rejects_symlink_replacing_regular_file(self):
        # Unconditional unit test of regular() rejecting S_IFLNK on all platforms.
        fake_stat = mock.Mock(st_mode=stat.S_IFLNK | 0o777)
        fake_path = mock.Mock()
        fake_path.lstat.return_value = fake_stat
        fake_path.__str__ = mock.Mock(return_value="/tmp/symlink-file")
        with self.assertRaises(ValueError) as ctx:
            self.release_mod.regular(fake_path)
        self.assertIn("expected a regular file", str(ctx.exception))

        # Full CLI end-to-end symlink test whenever the OS permits symlink creation.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            real_info = Path(tmp) / "REAL-BUILD-INFO"
            orig_info = fx["bundle_dir"] / "BUILD-INFO"
            real_info.write_bytes(orig_info.read_bytes())
            orig_info.unlink()
            try:
                os.symlink(str(real_info), str(orig_info))
            except (OSError, NotImplementedError):
                return
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "expected a regular file")

    def test_cli_validation_rejections(self):
        # candidate == baseline
        for ver in ("0.4.0", "0.5.0"):
            res = run_cli(
                REHEARSE_RELEASE, "--plan",
                "--candidate-version", ver,
                "--baseline-version", ver,
            )
            self.assert_fails(res, "must differ")

        # Malformed versions
        for bad in ("0.5.0.*", "../0.5.0", "v0.5.0", ""):
            res = run_cli(
                REHEARSE_RELEASE, "--plan",
                "--candidate-version", bad,
                "--baseline-version", "0.4.0",
            )
            self.assert_fails(res, "invalid candidate version")

        # Unknown baseline missing --baseline-sha256
        res_no_manifest = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.2.0",
            "--old-ctl-sha256", DUMMY_CTL_SHA256,
        )
        self.assert_fails(res_no_manifest, "requires --baseline-sha256")

        # Unknown baseline missing --old-ctl-sha256
        res_no_ctl = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.2.0",
            "--baseline-sha256", DUMMY_CTL_SHA256,
        )
        self.assert_fails(res_no_ctl, "requires --old-ctl-sha256")

        # Invalid hex hash
        res_bad_hex = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
            "--baseline-sha256", "not-a-sha256",
        )
        self.assert_fails(res_bad_hex, "invalid --baseline-sha256")

        # Duplicate --target
        res_dup_target = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
            "--target", "rocky8",
            "--target", "rocky8",
        )
        self.assert_fails(res_dup_target, "select only one --target")

        # --run without --target
        res_run_no_target = run_cli(
            REHEARSE_RELEASE, "--run",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
        )
        self.assert_fails(res_run_no_target, "--run requires exactly one --target")

    def test_native_pair_evr_verification_for_040_and_050(self):
        rpm_pair = [Path("/tmp/isg-cand.rpm"), Path("/tmp/isg-gui-cand.rpm")]
        deb_pair = [Path("/tmp/isg-cand.deb"), Path("/tmp/isg-gui-cand.deb")]

        for version in ("0.4.0", "0.5.0"):
            other = "0.5.0" if version == "0.4.0" else "0.4.0"

            # RPM matching EVR succeeds and calls check-package-split.py.
            with mock.patch.object(
                self.release_mod.subprocess,
                "check_output",
                side_effect=[
                    "isg {}-1.el8 x86_64\n".format(version),
                    "isg-gui {}-1.el8 x86_64\n".format(version),
                ],
            ) as mock_out, mock.patch.object(self.release_mod.subprocess, "check_call") as mock_call:
                self.release_mod.native_pair("rpm", rpm_pair, version)
                self.assertEqual(mock_out.call_count, 2)
                mock_call.assert_called_once()

            # RPM mismatched EVR fails before check-package-split.py.
            with mock.patch.object(
                self.release_mod.subprocess,
                "check_output",
                side_effect=["isg {}-1.el8 x86_64\n".format(other)],
            ), mock.patch.object(self.release_mod.subprocess, "check_call") as mock_call:
                with self.assertRaises(ValueError):
                    self.release_mod.native_pair("rpm", rpm_pair, version)
                mock_call.assert_not_called()

            # DEB matching EVR succeeds.
            with mock.patch.object(
                self.release_mod.subprocess,
                "check_output",
                side_effect=[
                    "isg {}-1 amd64\n".format(version),
                    "isg-gui {}-1 amd64\n".format(version),
                ],
            ) as mock_out, mock.patch.object(self.release_mod.subprocess, "check_call") as mock_call:
                self.release_mod.native_pair("deb", deb_pair, version)
                self.assertEqual(mock_out.call_count, 2)
                mock_call.assert_called_once()

            # DEB mismatched EVR fails.
            with mock.patch.object(
                self.release_mod.subprocess,
                "check_output",
                side_effect=["isg {}-1 amd64\n".format(other)],
            ), mock.patch.object(self.release_mod.subprocess, "check_call") as mock_call:
                with self.assertRaises(ValueError):
                    self.release_mod.native_pair("deb", deb_pair, version)
                mock_call.assert_not_called()

        # Wrapper rehearse-v04 native_pair defaults to 0.4.0 and rejects 0.5.0.
        with mock.patch.object(
            self.v04_mod._RELEASE.subprocess,
            "check_output",
            side_effect=["isg 0.4.0-1.el8 x86_64\n", "isg-gui 0.4.0-1.el8 x86_64\n"],
        ), mock.patch.object(self.v04_mod._RELEASE.subprocess, "check_call") as mock_call:
            self.v04_mod.native_pair("rpm", rpm_pair)
            mock_call.assert_called_once()

        with mock.patch.object(
            self.v04_mod._RELEASE.subprocess,
            "check_output",
            side_effect=["isg 0.5.0-1.el8 x86_64\n"],
        ), mock.patch.object(self.v04_mod._RELEASE.subprocess, "check_call") as mock_call:
            with self.assertRaises(ValueError):
                self.v04_mod.native_pair("rpm", rpm_pair)
            mock_call.assert_not_called()

    def test_release_manifest_crlf_and_truncated_line_count_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            sums = fx["bundle_dir"] / "SHA256SUMS"
            sums.write_bytes(sums.read_bytes().replace(b"\n", b"\r\n"))
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "release SHA256SUMS entry differs")

        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            sums = fx["bundle_dir"] / "SHA256SUMS"
            lines = sums.read_bytes().splitlines(keepends=True)
            sums.write_bytes(b"".join(lines[:-1]))
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "must cover five ELFs and BUILD-INFO")

    def test_default_plan_uses_workspace_version_and_040_baseline(self):
        buf = io.StringIO()
        with mock.patch.object(self.release_mod, "workspace_version", return_value="0.5.0"), \
             mock.patch.object(sys, "stdout", buf):
            self.release_mod.main(["--plan"])
        out = buf.getvalue()
        self.assertIn("official v0.4.0 -> candidate v0.5.0 -> official v0.4.0", out)
        self.assertIn(self.release_mod.KNOWN_BASELINES["0.4.0"]["sha256sums"], out)
        self.assertIn("/staging/v0.5.0/bundle", out)
        self.assertIn("/staging/v0.4.0", out)
        self.assertIn("ISG_V04_CTL", out)

    def test_run_guest_selects_baseline_ctl_env_and_scrubs_stale_env(self):
        for baseline_ver, expected_env, stale_env in (
            ("0.3.0", "ISG_V03_CTL", "ISG_V04_CTL"),
            ("0.4.0", "ISG_V04_CTL", "ISG_V03_CTL"),
        ):
            with tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                fx = build_synthetic_fixture(tmp_path / "fx", "0.5.0", baseline_ver)
                work_dir = tmp_path / "work"
                trusted_parent = tmp_path / "trusted"
                work_dir.mkdir()
                trusted_parent.mkdir()
                real_tmpdir = tempfile.TemporaryDirectory

                def fake_tmpdir(prefix="", dir=None):
                    return real_tmpdir(prefix=prefix, dir=str(trusted_parent))

                recorded = []

                def fake_logged(cmd, env, path):
                    recorded.append((list(cmd), dict(env), path))

                def fake_member(kind, path, member, destination=None):
                    if destination is not None:
                        destination.write_bytes(ELF_X86_64_DYN + b"fake-old-ctl")
                        return self.release_mod.file_digest(destination)
                    name = member.rsplit("/", 1)[1]
                    return self.release_mod.file_digest(fx["bundle_dir"] / name)

                ctl_digest = sha256_bytes(ELF_X86_64_DYN + b"fake-old-ctl")
                args = argparse.Namespace(
                    target="rocky8",
                    work_dir=str(work_dir),
                    baseline_dir=str(fx["baseline_dir"]),
                    baseline_version=baseline_ver,
                    baseline_sha256=fx["baseline_sha256"],
                    candidate_version="0.5.0",
                    old_ctl_sha256=ctl_digest,
                    ctl_env=expected_env,
                    installed_scope_test_bin=None,
                )
                old_pair = [fx["baseline_dir"] / n for n in pair_names("rpm", baseline_ver)]
                cand_pair = [fx["rpm_dir"] / n for n in pair_names("rpm", "0.5.0")]
                with mock.patch.dict(os.environ, {stale_env: "/stale/isgctl"}), \
                     mock.patch.object(sys, "stdout", io.StringIO()), \
                     mock.patch.object(self.release_mod.tempfile, "TemporaryDirectory", side_effect=fake_tmpdir), \
                     mock.patch.object(self.release_mod.subprocess, "check_call"), \
                     mock.patch.object(self.release_mod, "native_pair"), \
                     mock.patch.object(self.release_mod, "package_member", side_effect=fake_member), \
                     mock.patch.object(self.release_mod, "logged", side_effect=fake_logged):
                    self.release_mod.run_guest(args, fx["bundle_dir"], old_pair, cand_pair)

                self.assertEqual(len(recorded), 2)
                e2e_cmd, e2e_env, _ = recorded[0]
                self.assertIn("tests/v04_e2e.py", e2e_cmd)
                self.assertIn(expected_env, e2e_env)
                self.assertNotIn(stale_env, e2e_env)
                pkg_cmd, pkg_env, _ = recorded[1]
                self.assertIn("scripts/test-package.sh", pkg_cmd)
                self.assertEqual(pkg_env["ISG_PACKAGE_OFFLINE"], "1")

    def test_candidate_sha256_flag_in_plan_and_preflight(self):
        res_plan = run_cli(
            REHEARSE_RELEASE, "--plan",
            "--candidate-version", "0.5.0",
            "--baseline-version", "0.4.0",
            "--candidate-sha256", "/staging/v0.5.0/SHA256SUMS",
        )
        self.assertEqual(res_plan.returncode, 0, res_plan.stderr + res_plan.stdout)
        self.assertIn("--candidate-sha256 /staging/v0.5.0/SHA256SUMS", res_plan.stdout)

        def write_candidate_manifest(fx, path, extra_lines=()):
            entries = []
            for name in pair_names("rpm", "0.5.0"):
                entries.append("{}  {}\n".format(sha256_bytes((fx["rpm_dir"] / name).read_bytes()), name))
            for name in pair_names("deb", "0.5.0", labelled=True):
                entries.append("{}  {}\n".format(sha256_bytes((fx["deb_dir"] / name).read_bytes()), name))
            entries.extend(extra_lines)
            entries.sort(key=lambda ln: ln.split("  ", 1)[1])
            path.write_bytes("".join(entries).encode("ascii"))

        # Positive: full multi-distro release SHA256SUMS verifies staged RPM & DEB pairs.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            manifest = Path(tmp) / "SHA256SUMS"
            write_candidate_manifest(
                fx, manifest,
                extra_lines=(
                    "{}  isg-0.5.0-src.tar.gz\n".format("1" * 64),
                    "{}  isg_0.5.0-1_ubuntu22.04_amd64.deb\n".format("2" * 64),
                    "{}  isg_0.5.0-1_ubuntu26.04_amd64.deb\n".format("3" * 64),
                ),
            )
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
            self.assertIn("Candidate v0.5.0 SHA256SUMS verified:", res.stdout)
            self.assertIn("v0.5.0 manifest", res.stdout)

            # Mutate candidate RPM byte -> fails manifest verification.
            flip_last_byte(fx["rpm_dir"] / "isg-0.5.0-1.el8.x86_64.rpm")
            res_bad_rpm = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_bad_rpm, "differs from manifest")

        # Mutate candidate DEB byte, missing entry, CRLF, duplicate entry, empty manifest.
        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            manifest = Path(tmp) / "SHA256SUMS"
            write_candidate_manifest(fx, manifest)
            flip_last_byte(fx["deb_dir"] / "isg_0.5.0-1_ubuntu24.04_amd64.deb")
            res = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--target", "ubuntu24.04",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res, "differs from manifest")

        with tempfile.TemporaryDirectory() as tmp:
            fx = build_synthetic_fixture(tmp, "0.5.0", "0.4.0")
            manifest = Path(tmp) / "SHA256SUMS"
            write_candidate_manifest(fx, manifest)
            raw_lines = manifest.read_bytes().splitlines(keepends=True)

            # Missing DEB entry.
            manifest.write_bytes(b"".join(ln for ln in raw_lines if b"isg_0.5.0-1_" not in ln))
            res_missing = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_missing, "missing from manifest")

            # CRLF rejected.
            manifest.write_bytes(b"".join(raw_lines).replace(b"\n", b"\r\n"))
            res_crlf = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_crlf, "malformed candidate SHA256SUMS")

            # Duplicate entry rejected.
            manifest.write_bytes(b"".join(raw_lines + [raw_lines[0]]))
            res_dup = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_dup, "duplicate candidate SHA256SUMS")

            # Empty manifest rejected.
            manifest.write_bytes(b"")
            res_empty = run_cli(
                REHEARSE_RELEASE, "--preflight",
                "--candidate-version", "0.5.0",
                "--baseline-version", "0.4.0",
                "--baseline-sha256", fx["baseline_sha256"],
                "--candidate-sha256", manifest,
                "--release-dir", fx["bundle_dir"],
                "--rpm-dir", fx["rpm_dir"],
                "--deb-dir", fx["deb_dir"],
                "--baseline-dir", fx["baseline_dir"],
            )
            self.assert_fails(res_empty, "empty candidate SHA256SUMS")

    def test_run_guest_deb_payload_checks_050_and_040_and_candidate_manifest(self):
        packaging_map = {
            "usr/lib/systemd/system/isg-compute.socket": REPO_ROOT / "packaging/systemd/isg-compute.socket",
            "usr/lib/systemd/system/isg-compute@.service": REPO_ROOT / "packaging/systemd/isg-compute@.service",
            "usr/lib/udev/rules.d/70-isg.rules": REPO_ROOT / "packaging/udev/70-isg.rules",
            "usr/share/isg/compute-video-group.conf": REPO_ROOT / "packaging/systemd/compute-video-group.conf",
        }

        def run_deb_guest(cand_ver, base_ver, tamper_member=None, with_cand_manifest=False, tamper_manifest=False):
            with tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                fx = build_synthetic_fixture(tmp_path / "fx", cand_ver, base_ver, include_rpm=False, include_deb=True)
                work_dir = tmp_path / "work"
                trusted_parent = tmp_path / "trusted"
                work_dir.mkdir()
                trusted_parent.mkdir()
                real_tmpdir = tempfile.TemporaryDirectory

                def fake_tmpdir(prefix="", dir=None):
                    return real_tmpdir(prefix=prefix, dir=str(trusted_parent))

                checked_members = []

                def fake_member(kind, path, member, destination=None):
                    checked_members.append(member)
                    if destination is not None:
                        destination.write_bytes(ELF_X86_64_DYN + b"fake-old-ctl")
                        return self.release_mod.file_digest(destination)
                    if member == tamper_member:
                        return "0" * 64
                    if member in packaging_map:
                        return self.release_mod.file_digest(packaging_map[member])
                    name = member.rsplit("/", 1)[1]
                    return self.release_mod.file_digest(fx["bundle_dir"] / name)

                cand_manifest = None
                if with_cand_manifest:
                    cand_manifest = tmp_path / "CANDIDATE-SHA256SUMS"
                    lines = []
                    for name in pair_names("deb", cand_ver, labelled=True):
                        dig = "f" * 64 if tamper_manifest else sha256_bytes((fx["deb_dir"] / name).read_bytes())
                        lines.append("{}  {}\n".format(dig, name))
                    cand_manifest.write_bytes("".join(lines).encode("ascii"))

                ctl_digest = sha256_bytes(ELF_X86_64_DYN + b"fake-old-ctl")
                args = argparse.Namespace(
                    target="ubuntu24.04",
                    work_dir=str(work_dir),
                    baseline_dir=str(fx["baseline_dir"]),
                    baseline_version=base_ver,
                    baseline_sha256=fx["baseline_sha256"],
                    candidate_version=cand_ver,
                    candidate_sha256=str(cand_manifest) if cand_manifest else None,
                    old_ctl_sha256=ctl_digest,
                    ctl_env="ISG_V04_CTL" if base_ver == "0.4.0" else "ISG_V03_CTL",
                    installed_scope_test_bin=None,
                )
                old_pair = [fx["baseline_dir"] / n for n in pair_names("deb", base_ver)]
                cand_pair = [fx["deb_dir"] / n for n in pair_names("deb", cand_ver)]
                with mock.patch.object(sys, "stdout", io.StringIO()), \
                     mock.patch.object(self.release_mod.tempfile, "TemporaryDirectory", side_effect=fake_tmpdir), \
                     mock.patch.object(self.release_mod.subprocess, "check_call"), \
                     mock.patch.object(self.release_mod, "native_pair"), \
                     mock.patch.object(self.release_mod, "package_member", side_effect=fake_member), \
                     mock.patch.object(self.release_mod, "logged"):
                    self.release_mod.run_guest(args, fx["bundle_dir"], old_pair, cand_pair)
                return checked_members

        # v0.5.0 DEB checks socket, compute@.service, udev rules, AND compute-video-group.conf.
        seen_050 = run_deb_guest("0.5.0", "0.4.0", with_cand_manifest=True)
        for required in packaging_map:
            self.assertIn(required, seen_050)

        # Tampering with isg-compute@.service or compute-video-group.conf fails pre-install.
        for critical in ("usr/lib/systemd/system/isg-compute@.service", "usr/share/isg/compute-video-group.conf"):
            with self.assertRaises(ValueError) as ctx:
                run_deb_guest("0.5.0", "0.4.0", tamper_member=critical)
            self.assertIn(critical, str(ctx.exception))

        # Tampered candidate manifest fails inside run_guest too.
        with self.assertRaises(ValueError) as ctx:
            run_deb_guest("0.5.0", "0.4.0", with_cand_manifest=True, tamper_manifest=True)
        self.assertIn("differs from manifest", str(ctx.exception))

        # v0.4.0 DEB checks socket, compute@.service, udev rules, and does NOT require compute-video-group.conf.
        seen_040 = run_deb_guest("0.4.0", "0.3.0")
        self.assertIn("usr/lib/systemd/system/isg-compute@.service", seen_040)
        self.assertIn("usr/lib/systemd/system/isg-compute.socket", seen_040)
        self.assertIn("usr/lib/udev/rules.d/70-isg.rules", seen_040)
        self.assertNotIn("usr/share/isg/compute-video-group.conf", seen_040)


if __name__ == "__main__":
    unittest.main()
