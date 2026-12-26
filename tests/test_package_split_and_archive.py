#!/usr/bin/env python3
"""Offline mutation tests for check-package-split.py, source-archive.py, and desktop/check.py."""

import contextlib
import gzip
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import types
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[1]
SPLIT_SCRIPT = REPO_ROOT / "scripts" / "check-package-split.py"
ARCHIVE_SCRIPT = REPO_ROOT / "scripts" / "source-archive.py"
DESKTOP_DIR = REPO_ROOT / "packaging" / "desktop"
DESKTOP_CHECK = DESKTOP_DIR / "check.py"


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, str(path))
    if spec is None or spec.loader is None:
        raise ImportError("cannot load " + str(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def make_tar_bytes(entries):
    """Build an in-memory tar archive from [(path, is_file), ...]."""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w", format=tarfile.GNU_FORMAT) as archive:
        for path, is_file in entries:
            info = tarfile.TarInfo(name=path)
            if is_file:
                info.type = tarfile.REGTYPE
                info.size = 0
                archive.addfile(info, io.BytesIO(b""))
            else:
                info.type = tarfile.DIRTYPE
                archive.addfile(info)
    return buf.getvalue()


class FakePopen:
    def __init__(self, payload_bytes, rc=0):
        self.stdout = io.BytesIO(payload_bytes)
        self._rc = rc

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stdout.close()
        return False

    def wait(self):
        return self._rc


class CheckPackageSplitMutationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_module("test_isg_check_package_split", SPLIT_SCRIPT)

    def _deb_fixture(self, version="0.5.0-1", unit_prefix="/usr/lib",
                     core_depends="libc6 (>= 2.28), systemd, udev",
                     core_recommends="", core_suggests="python3",
                     gui_depends=None,
                     core_files=None, gui_files=None):
        if gui_depends is None:
            gui_depends = (
                "isg (= {}), libc6 (>= 2.28), libx11-6, libx11-xcb1, libxcb1, libxcursor1, "
                "libxi6, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, "
                "libwayland-egl1, libegl1, libgl1, hicolor-icon-theme"
            ).format(version)
        if core_files is None:
            core_files = [
                ("./usr/libexec/isg/isg-compute-worker", True),
                ("." + unit_prefix + "/systemd/system/isg-compute.socket", True),
                ("." + unit_prefix + "/systemd/system/isg-compute@.service", True),
                ("./usr/share/isg/compute-video-group.conf", True),
            ]
        if gui_files is None:
            gui_files = [("./usr/bin/isg-gui", True)]
        fields = {
            "core.deb": {
                "Package": "isg", "Version": version, "Architecture": "amd64",
                "Depends": core_depends, "Pre-Depends": "",
                "Recommends": core_recommends, "Suggests": core_suggests, "Enhances": "",
            },
            "gui.deb": {
                "Package": "isg-gui", "Version": version, "Architecture": "amd64",
                "Depends": gui_depends, "Pre-Depends": "",
                "Recommends": "", "Suggests": "", "Enhances": "",
            },
        }
        tars = {
            "core.deb": make_tar_bytes(core_files),
            "gui.deb": make_tar_bytes(gui_files),
        }

        def fake_query(*args):
            # dpkg-deb -f <filename> <field>
            self.assertEqual(args[:2], ("dpkg-deb", "-f"))
            return fields[args[2]][args[3]]

        def fake_popen(cmd, stdout=None):
            self.assertEqual(cmd[:2], ["dpkg-deb", "--fsys-tarfile"])
            return FakePopen(tars[cmd[2]])

        return fake_query, fake_popen

    def _rpm_fixture(self, version="0.5.0-1.el8",
                     core_requires=("systemd", "policycoreutils", "glibc"),
                     core_recommends=(),
                     gui_requires=None,
                     core_files=None, gui_files=None):
        ver, rel = version.split("-", 1)
        if gui_requires is None:
            gui_requires = [
                "isg(x86-64) = " + version,
                "hicolor-icon-theme",
                "libX11.so.6()(64bit)",
                "libX11-xcb.so.1()(64bit)",
                "libxcb.so.1()(64bit)",
                "libXcursor.so.1()(64bit)",
                "libXi.so.6()(64bit)",
                "libxkbcommon.so.0()(64bit)",
                "libxkbcommon-x11.so.0()(64bit)",
                "libwayland-client.so.0()(64bit)",
                "libwayland-egl.so.1()(64bit)",
                "libEGL.so.1()(64bit)",
                "libGL.so.1()(64bit)",
            ]
        if core_files is None:
            core_files = [
                ("/usr/libexec/isg/isg-compute-worker", "-rwxr-xr-x"),
                ("/usr/lib/systemd/system/isg-compute.socket", "-rw-r--r--"),
                ("/usr/lib/systemd/system/isg-compute@.service", "-rw-r--r--"),
                ("/usr/share/isg/compute-video-group.conf", "-rw-r--r--"),
            ]
        if gui_files is None:
            gui_files = [("/usr/bin/isg-gui", "-rwxr-xr-x")]

        def fake_query(*args):
            self.assertEqual(args[:2], ("rpm", "-qp"))
            pkg = args[-1]
            if args[2] == "--queryformat":
                fmt = args[3]
                if fmt == "%{NAME}":
                    return "isg" if pkg == "core.rpm" else "isg-gui"
                if fmt == "%{VERSION}-%{RELEASE}":
                    return "{}-{}".format(ver, rel)
                if fmt == "%{ARCH}":
                    return "x86_64"
                if "FILENAMES" in fmt:
                    rows = core_files if pkg == "core.rpm" else gui_files
                    return "\n".join("{}\t{}".format(n, m) for n, m in rows)
            if args[2] == "--requires":
                return "\n".join(core_requires if pkg == "core.rpm" else gui_requires)
            if args[2] == "--recommends":
                return "\n".join(core_recommends if pkg == "core.rpm" else ())
            return ""

        return fake_query

    def _run_verify(self, kind, fake_query, fake_popen=None):
        with contextlib.redirect_stdout(io.StringIO()), \
             mock.patch.object(self.mod, "query", side_effect=fake_query):
            if fake_popen is not None:
                with mock.patch.object(self.mod.subprocess, "Popen", side_effect=fake_popen):
                    self.mod.verify(kind, "core." + kind, "gui." + kind)
            else:
                self.mod.verify(kind, "core." + kind, "gui." + kind)

    def test_valid_deb_and_rpm_baselines_and_v050_pass(self):
        # v0.5.0 DEB (/usr/lib Noble/Resolute and /lib Jammy).
        for prefix in ("/usr/lib", "/lib"):
            fq, fp = self._deb_fixture(version="0.5.0-1", unit_prefix=prefix)
            self._run_verify("deb", fq, fp)

        # v0.5.0 RPM passes.
        self._run_verify("rpm", self._rpm_fixture(version="0.5.0-1.el8"))

        # v0.4.0 baseline tolerance: compute worker + units required, video drop-in NOT required.
        core_04 = [
            ("./usr/libexec/isg/isg-compute-worker", True),
            ("./usr/lib/systemd/system/isg-compute.socket", True),
            ("./usr/lib/systemd/system/isg-compute@.service", True),
        ]
        fq, fp = self._deb_fixture(version="0.4.0-1", core_files=core_04)
        self._run_verify("deb", fq, fp)

        rpm_04 = [
            ("/usr/libexec/isg/isg-compute-worker", "-rwxr-xr-x"),
            ("/usr/lib/systemd/system/isg-compute.socket", "-rw-r--r--"),
            ("/usr/lib/systemd/system/isg-compute@.service", "-rw-r--r--"),
        ]
        self._run_verify("rpm", self._rpm_fixture(version="0.4.0-1.el8", core_files=rpm_04))

        # v0.3.0 baseline tolerance: no compute worker or units required.
        fq, fp = self._deb_fixture(version="0.3.0-1", core_files=[("./usr/sbin/isgd", True)])
        self._run_verify("deb", fq, fp)

        # Non-graphics glib / glibc must NOT be falsely rejected by GRAPHICS regex.
        fq, fp = self._deb_fixture(core_depends="libc6 (>= 2.28), libglib2.0-0, systemd")
        self._run_verify("deb", fq, fp)

    def test_graphics_leak_into_core_package_fails(self):
        leaks = (
            "libgl1",
            "libGL.so.1()(64bit)",
            "libwayland-client0",
            "libvulkan1",
            "mesa-dri-drivers",
            "libx11-6",
            "hicolor-icon-theme",
            "isg-gui",
        )
        for dep in leaks:
            fq, fp = self._deb_fixture(core_recommends=dep)
            with self.assertRaises(ValueError) as ctx:
                self._run_verify("deb", fq, fp)
            self.assertIn("graphics dependencies in headless package", str(ctx.exception))

            fq_rpm = self._rpm_fixture(core_recommends=(dep,))
            with self.assertRaises(ValueError) as ctx:
                self._run_verify("rpm", fq_rpm)
            self.assertIn("graphics dependencies in headless package", str(ctx.exception))

    def test_wrong_gui_pin_and_missing_desktop_deps_fail(self):
        # Relaxed DEB pin (>= instead of =) fails.
        fq, fp = self._deb_fixture(
            gui_depends="isg (>= 0.5.0-1), libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, "
                        "libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-egl1, "
                        "libegl1, libgl1, hicolor-icon-theme"
        )
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("missing required same-version core dependency", str(ctx.exception))

        # Missing desktop runtime dependency fails.
        fq, fp = self._deb_fixture(
            gui_depends="isg (= 0.5.0-1), libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6, "
                        "libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libegl1, libgl1, "
                        "hicolor-icon-theme"
        )
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("libwayland-egl1", str(ctx.exception))

        # RPM wrong pin fails.
        fq_rpm = self._rpm_fixture(gui_requires=["isg = 0.5.0-1.el8", "hicolor-icon-theme"])
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("rpm", fq_rpm)
        self.assertIn("isg(x86-64) = 0.5.0-1.el8", str(ctx.exception))

    def test_compute_file_and_video_dropin_ownership_mutations_fail(self):
        # Missing compute-video-group.conf on >= 0.5.0 fails.
        no_dropin = [
            ("./usr/libexec/isg/isg-compute-worker", True),
            ("./usr/lib/systemd/system/isg-compute.socket", True),
            ("./usr/lib/systemd/system/isg-compute@.service", True),
        ]
        fq, fp = self._deb_fixture(version="0.5.0-1", core_files=no_dropin)
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("compute-video-group.conf", str(ctx.exception))

        # compute-video-group.conf leaking into isg-gui fails.
        fq, fp = self._deb_fixture(
            version="0.5.0-1",
            gui_files=[("./usr/bin/isg-gui", True), ("./usr/share/isg/compute-video-group.conf", True)],
        )
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("compute-video-group.conf", str(ctx.exception))

        # compute-video-group.conf as a directory instead of regular file fails.
        dir_dropin = no_dropin + [("./usr/share/isg/compute-video-group.conf", False)]
        fq, fp = self._deb_fixture(version="0.5.0-1", core_files=dir_dropin)
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("compute-video-group.conf", str(ctx.exception))

        # Compute worker leaking into isg-gui fails.
        fq, fp = self._deb_fixture(
            version="0.5.0-1",
            gui_files=[("./usr/bin/isg-gui", True), ("./usr/libexec/isg/isg-compute-worker", True)],
        )
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("isg-compute-worker", str(ctx.exception))

        # Unit duplicated in both /lib and /usr/lib fails.
        dup_unit = [
            ("./usr/libexec/isg/isg-compute-worker", True),
            ("./lib/systemd/system/isg-compute.socket", True),
            ("./usr/lib/systemd/system/isg-compute.socket", True),
            ("./usr/lib/systemd/system/isg-compute@.service", True),
            ("./usr/share/isg/compute-video-group.conf", True),
        ]
        fq, fp = self._deb_fixture(version="0.5.0-1", core_files=dup_unit)
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("deb", fq, fp)
        self.assertIn("isg-compute.socket", str(ctx.exception))

        # RPM missing compute-video-group.conf on >= 0.5.0 fails.
        rpm_no_dropin = [
            ("/usr/libexec/isg/isg-compute-worker", "-rwxr-xr-x"),
            ("/usr/lib/systemd/system/isg-compute.socket", "-rw-r--r--"),
            ("/usr/lib/systemd/system/isg-compute@.service", "-rw-r--r--"),
        ]
        with self.assertRaises(ValueError) as ctx:
            self._run_verify("rpm", self._rpm_fixture(version="0.5.0-1.el8", core_files=rpm_no_dropin))
        self.assertIn("compute-video-group.conf", str(ctx.exception))


class SourceArchiveMutationTest(unittest.TestCase):
    def _make_fake_repo(self, tmp):
        repo = Path(tmp).resolve() / "repo"
        scripts_dir = repo / "scripts"
        scripts_dir.mkdir(parents=True)
        script_copy = scripts_dir / "source-archive.py"
        shutil.copy2(str(ARCHIVE_SCRIPT), str(script_copy))
        return repo, script_copy

    def _run_archive(self, script_copy, out_tar, records_bytes):
        return subprocess.run(
            [sys.executable, "-B", str(script_copy), str(out_tar)],
            input=records_bytes,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

    def _nul_list(self, names):
        return b"".join(name.encode("utf-8") + b"\0" for name in names)

    def test_mode_bits_and_deterministic_gzip(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, script_copy = self._make_fake_repo(tmp)
            files = {
                "README.md": b"hello\n",
                "scripts/build.sh": b"echo hi\n",
                "packaging/deb/postinst": b"echo hook\n",
                "packaging/deb/prerm": b"echo hook\n",
                "packaging/deb/postrm": b"echo hook\n",
                "tools/cli": b"#!/usr/bin/env python3\nprint(1)\n",
                "tools/spaced_shebang": b"#! /bin/sh\necho ok\n",
                "data/not_shebang.txt": b"#!relative/path\n",
            }
            for rel, content in files.items():
                target = repo.joinpath(*rel.split("/"))
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(content)

            out1 = Path(tmp).resolve() / "out1.tar.gz"
            out2 = Path(tmp).resolve() / "out2.tar.gz"
            names_a = sorted(files.keys())
            names_b = list(reversed(names_a))

            res1 = self._run_archive(script_copy, out1, self._nul_list(names_a))
            self.assertEqual(res1.returncode, 0, res1.stderr.decode("utf-8", "replace"))
            res2 = self._run_archive(script_copy, out2, self._nul_list(names_b))
            self.assertEqual(res2.returncode, 0, res2.stderr.decode("utf-8", "replace"))

            raw1, raw2 = out1.read_bytes(), out2.read_bytes()
            # Reproducible byte-for-byte gzip output regardless of input order.
            self.assertEqual(hashlib.sha256(raw1).hexdigest(), hashlib.sha256(raw2).hexdigest())
            # Gzip header mtime (bytes 4..8) must be zero.
            self.assertEqual(raw1[4:8], b"\x00\x00\x00\x00")

            with gzip.GzipFile(fileobj=io.BytesIO(raw1), mode="rb") as gz, \
                 tarfile.open(fileobj=gz, mode="r:") as tar:
                members = tar.getmembers()
                self.assertEqual([m.name for m in members], names_a)
                modes = {m.name: m.mode for m in members}
                self.assertEqual(modes["README.md"], 0o644)
                self.assertEqual(modes["data/not_shebang.txt"], 0o644)
                self.assertEqual(modes["scripts/build.sh"], 0o755)
                self.assertEqual(modes["packaging/deb/postinst"], 0o755)
                self.assertEqual(modes["packaging/deb/prerm"], 0o755)
                self.assertEqual(modes["packaging/deb/postrm"], 0o755)
                self.assertEqual(modes["tools/cli"], 0o755)
                self.assertEqual(modes["tools/spaced_shebang"], 0o755)
                for m in members:
                    self.assertEqual(m.uid, 0)
                    self.assertEqual(m.gid, 0)
                    self.assertEqual(m.mtime, 0)

    def test_private_dirs_and_excluded_extensions_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, script_copy = self._make_fake_repo(tmp)
            out = Path(tmp).resolve() / "out.tar.gz"

            for bad_dir in (".tmp-codex", ".tmp-isg-qa", ".git", "target", "Target",
                            "__pycache__", "rea-db", "unpacked"):
                rel = bad_dir + "/leak.txt"
                p = repo / bad_dir / "leak.txt"
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(b"secret")
                res = self._run_archive(script_copy, out, self._nul_list([rel]))
                self.assertNotEqual(res.returncode, 0, "accepted private dir " + rel)
                self.assertIn(b"Private input or temporary file", res.stderr)

            for bad_ext in (".7z", ".zip", ".ZIP", ".exe", ".dll", ".sys",
                            ".qcow2", ".vhdx", ".img", ".pyc"):
                rel = "blob" + bad_ext
                (repo / rel).write_bytes(b"binary")
                res = self._run_archive(script_copy, out, self._nul_list([rel]))
                self.assertNotEqual(res.returncode, 0, "accepted excluded extension " + rel)
                self.assertIn(b"Private input or temporary file", res.stderr)

    def test_traversal_duplicates_output_inside_repo_and_symlinks_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, script_copy = self._make_fake_repo(tmp)
            (repo / "a.txt").write_bytes(b"ok")
            out = Path(tmp).resolve() / "out.tar.gz"

            # Output inside checkout rejected.
            res_inside = self._run_archive(script_copy, repo / "inside.tar.gz", self._nul_list(["a.txt"]))
            self.assertNotEqual(res_inside.returncode, 0)
            self.assertIn(b"outside the checkout", res_inside.stderr)

            # Empty input, missing NUL terminator, duplicate entries rejected.
            for bad_stdin in (b"", b"a.txt", b"a.txt\0a.txt\0"):
                res = self._run_archive(script_copy, out, bad_stdin)
                self.assertNotEqual(res.returncode, 0)
                self.assertIn(b"NUL-terminated file list", res.stderr)

            # Invalid/traversal/empty paths rejected.
            for bad_path in ("", "../escape.txt", "sub/../a.txt", "/abs/path.txt",
                             "a\\b.txt", "C:drive.txt", "./a.txt"):
                res = self._run_archive(script_copy, out, self._nul_list([bad_path]))
                self.assertNotEqual(res.returncode, 0, "accepted bad path " + bad_path)
                self.assertIn(b"Invalid archive path", res.stderr)

            # Directory listed as source file rejected.
            (repo / "subdir").mkdir()
            res_dir = self._run_archive(script_copy, out, self._nul_list(["subdir"]))
            self.assertNotEqual(res_dir.returncode, 0)
            self.assertIn(b"Expected a regular source file", res_dir.stderr)

            # Symlink rejection (real symlink when OS allows, plus unconditional resolve-mismatch test).
            link_path = repo / "link.txt"
            try:
                os.symlink(str(repo / "a.txt"), str(link_path))
            except (OSError, NotImplementedError):
                pass
            else:
                res_link = self._run_archive(script_copy, out, self._nul_list(["link.txt"]))
                self.assertNotEqual(res_link.returncode, 0)
                self.assertIn(b"Expected a regular source file", res_link.stderr)

            # Unconditional in-process symlink guard test (simulating source.resolve() != source).
            mod = load_module("test_isg_source_archive_unit", script_copy)
            real_resolve = Path.resolve

            def fake_resolve(self_path, *args, **kwargs):
                if self_path.name == "a.txt":
                    return repo / "redirected.txt"
                return real_resolve(self_path, *args, **kwargs)

            fake_stdin = types.SimpleNamespace(buffer=io.BytesIO(b"a.txt\0"))
            with mock.patch.object(sys, "argv", [str(script_copy), str(out)]), \
                 mock.patch.object(sys, "stdin", fake_stdin), \
                 mock.patch.object(Path, "resolve", fake_resolve):
                with self.assertRaises(ValueError) as ctx:
                    mod.main()
            self.assertIn("Expected a regular source file", str(ctx.exception))


class DesktopCheckMutationTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_module("test_isg_desktop_check", DESKTOP_CHECK)

    def _copy_desktop_sources(self, tmp):
        dst = Path(tmp) / "desktop"
        dst.mkdir()
        for name in ("isg-gui.desktop", "isg-gui.svg", "io.github.skywalkeramd.isg.metainfo.xml"):
            shutil.copy2(str(DESKTOP_DIR / name), str(dst / name))
        return dst

    def _run_cli(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(DESKTOP_CHECK)] + [str(a) for a in args],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            universal_newlines=True,
        )

    def assert_cli_fails(self, res, fragment):
        combined = (res.stdout or "") + "\n" + (res.stderr or "")
        self.assertNotEqual(res.returncode, 0, "expected failure, got pass:\n" + combined)
        self.assertIn(fragment, combined)

    def test_intact_repo_desktop_metadata_passes(self):
        res = self._run_cli(DESKTOP_DIR)
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

    def test_desktop_and_appstream_mutations_fail(self):
        mutations = (
            ("isg-gui.desktop", "Exec=isg-gui", "Exec=/bin/sh", "wrong launch command"),
            ("isg-gui.desktop", "Terminal=false", "Terminal=true", "wrong launch command"),
            ("isg-gui.desktop", "Terminal=false", "Terminal=false\nDBusActivatable=true",
             "unexpected additional desktop launch route"),
            ("isg-gui.desktop", "Terminal=false", "Terminal=false\n\n[Desktop Action Extra]\nExec=isg-gui",
             "unexpected additional desktop launch route"),
            ("io.github.skywalkeramd.isg.metainfo.xml", "<name>ISG GPU Control</name>",
             "<name>Wrong Name</name>", "name must contain"),
            ("io.github.skywalkeramd.isg.metainfo.xml", "<binary>isg-gui</binary>",
             "<binary>other-gui</binary>", "provides/binary must contain"),
            ("io.github.skywalkeramd.isg.metainfo.xml", "<launchable type=\"desktop-id\">isg-gui.desktop</launchable>",
             "<launchable type=\"desktop-id\">isg-gui.desktop</launchable><launchable type=\"url\">https://example.invalid</launchable>",
             "exactly one AppStream launch target"),
            ("io.github.skywalkeramd.isg.metainfo.xml", "<category>Monitor</category>", "",
             "categories differ"),
            ("isg-gui.svg", None, "<html/>", "expected an SVG icon"),
        )
        for filename, old, new, fragment in mutations:
            with tempfile.TemporaryDirectory() as tmp:
                dst = self._copy_desktop_sources(tmp)
                target = dst / filename
                if old is None:
                    target.write_text(new, encoding="utf-8")
                else:
                    text = target.read_text(encoding="utf-8")
                    self.assertIn(old, text)
                    target.write_text(text.replace(old, new, 1), encoding="utf-8")
                res = self._run_cli(dst)
                self.assert_cli_fails(res, fragment)

    def test_installed_root_mode_and_symlink_guards(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "stage"
            binary = root / "usr/bin/isg-gui"
            desktop = root / "usr/share/applications/isg-gui.desktop"
            icon = root / "usr/share/icons/hicolor/scalable/apps/isg-gui.svg"
            metainfo = root / "usr/share/metainfo/io.github.skywalkeramd.isg.metainfo.xml"
            for p in (binary, desktop, icon, metainfo):
                p.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(b"ELF")
            shutil.copy2(str(DESKTOP_DIR / "isg-gui.desktop"), str(desktop))
            shutil.copy2(str(DESKTOP_DIR / "isg-gui.svg"), str(icon))
            shutil.copy2(str(DESKTOP_DIR / "io.github.skywalkeramd.isg.metainfo.xml"), str(metainfo))

            # Unconditional mocked-mode check (works on Windows and Linux).
            mode_map = {
                binary: stat.S_IFREG | 0o755,
                desktop: stat.S_IFREG | 0o644,
                icon: stat.S_IFREG | 0o644,
                metainfo: stat.S_IFREG | 0o644,
            }

            def fake_lstat(self_path):
                return mock.Mock(st_mode=mode_map[self_path])

            with contextlib.redirect_stdout(io.StringIO()), \
                 mock.patch.object(Path, "lstat", fake_lstat):
                self.mod.check(DESKTOP_DIR, root)

            # Wrong mode on binary (0644 instead of 0755) fails.
            mode_map[binary] = stat.S_IFREG | 0o644
            with mock.patch.object(Path, "lstat", fake_lstat):
                with self.assertRaises(ValueError) as ctx:
                    self.mod.check(DESKTOP_DIR, root)
            self.assertIn("0755", str(ctx.exception))
            mode_map[binary] = stat.S_IFREG | 0o755

            # Symlink replacing desktop entry fails.
            mode_map[desktop] = stat.S_IFLNK | 0o777
            with mock.patch.object(Path, "lstat", fake_lstat):
                with self.assertRaises(ValueError) as ctx:
                    self.mod.check(DESKTOP_DIR, root)
            self.assertIn("0644", str(ctx.exception))

            # Real POSIX permissions test on Linux.
            if os.name == "posix":
                os.chmod(str(binary), 0o755)
                for p in (desktop, icon, metainfo):
                    os.chmod(str(p), 0o644)
                res_ok = self._run_cli("--installed-root", root)
                self.assertEqual(res_ok.returncode, 0, res_ok.stderr + res_ok.stdout)

                os.chmod(str(desktop), 0o755)
                res_bad = self._run_cli("--installed-root", root)
                self.assert_cli_fails(res_bad, "0644")


if __name__ == "__main__":
    unittest.main()
