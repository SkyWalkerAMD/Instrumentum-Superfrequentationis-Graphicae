#!/usr/bin/env python3
"""Offline unit and mutation test suite for scripts/test-installed-compute.py."""

import collections
import importlib.util
from pathlib import Path
import sys
import tempfile
import types
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / "scripts" / "test-installed-compute.py"

FakePasswd = collections.namedtuple("FakePasswd", "pw_name pw_uid pw_gid")
FakeGroup = collections.namedtuple("FakeGroup", "gr_name gr_gid")


def load_installed_compute():
    stubs = {}
    for mod_name in ("pwd", "grp"):
        if mod_name not in sys.modules:
            try:
                __import__(mod_name)
            except ImportError:
                stub = types.ModuleType(mod_name)
                if mod_name == "pwd":
                    stub.getpwnam = None
                else:
                    stub.getgrnam = None
                stubs[mod_name] = stub
                sys.modules[mod_name] = stub
    try:
        spec = importlib.util.spec_from_file_location("test_isg_installed_compute", str(SCRIPT))
        if spec is None or spec.loader is None:
            raise ImportError("cannot load " + str(SCRIPT))
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module
    finally:
        for mod_name in stubs:
            sys.modules.pop(mod_name, None)


def mountinfo_line(mount_id, parent_id, dev, mount_root, mount_point, opts, fstype,
                   optional="", source="tmpfs", super_opts="rw"):
    if optional:
        return "{} {} {} {} {} {} {} - {} {} {}".format(
            mount_id, parent_id, dev, mount_root, mount_point, opts, optional, fstype, source, super_opts
        )
    return "{} {} {} {} {} {} - {} {} {}".format(
        mount_id, parent_id, dev, mount_root, mount_point, opts, fstype, source, super_opts
    )


class InstalledComputeUnitTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_installed_compute()

    def test_parse_mountinfo_valid_and_malformed(self):
        with tempfile.TemporaryDirectory() as tmp:
            mi = Path(tmp) / "mountinfo"
            mi.write_text(
                "\n".join([
                    mountinfo_line(20, 1, "0:24", "/", "/run", "rw,nosuid,nodev", "tmpfs",
                                   optional="shared:1 master:2"),
                    mountinfo_line(35, 20, "0:99", "/", "/run", "ro,nosuid,nodev", "tmpfs"),
                    mountinfo_line(36, 35, "0:24", "/udev/data", "/run/udev/data", "ro,nosuid", "tmpfs",
                                   optional="unbindable"),
                ]) + "\n",
                encoding="utf-8",
            )
            mounts = self.mod.parse_mountinfo(mi, "worker")
            self.assertEqual(len(mounts), 3)
            self.assertEqual(mounts[0].mount_id, 20)
            self.assertEqual(mounts[0].parent_id, 1)
            self.assertEqual(mounts[0].dev, "0:24")
            self.assertEqual(mounts[0].mount_root, "/")
            self.assertEqual(mounts[0].mount_point, "/run")
            self.assertEqual(mounts[0].opts, ["rw", "nosuid", "nodev"])
            self.assertEqual(mounts[0].fstype, "tmpfs")
            self.assertEqual(mounts[2].mount_point, "/run/udev/data")

            # Missing " - " separator.
            mi.write_text("20 1 0:24 / /run rw tmpfs tmpfs rw\n", encoding="utf-8")
            with self.assertRaises(ValueError) as ctx:
                self.mod.parse_mountinfo(mi, "worker")
            self.assertIn("malformed worker mountinfo", str(ctx.exception))

            # Too few left fields.
            mi.write_text("20 1 0:24 / /run - tmpfs tmpfs rw\n", encoding="utf-8")
            with self.assertRaises(ValueError) as ctx:
                self.mod.parse_mountinfo(mi, "worker")
            self.assertIn("incomplete worker mountinfo", str(ctx.exception))

            # Missing right fstype field.
            mi.write_text("20 1 0:24 / /run ro - \n", encoding="utf-8")
            with self.assertRaises(ValueError) as ctx:
                self.mod.parse_mountinfo(mi, "worker")
            self.assertIn("incomplete worker mountinfo", str(ctx.exception))

    def test_active_run_mount_across_systemd_eras(self):
        Mount = self.mod.Mount

        # Single /run mount (systemd 255/257 detached /run or non-overmounted).
        m_root = Mount(10, 1, "8:1", "/", "/", ["ro"], "ext4")
        m_run = Mount(42, 10, "0:88", "/", "/run", ["ro", "nosuid"], "tmpfs")
        active, shadowed = self.mod.active_run_mount([m_root, m_run], "worker")
        self.assertEqual(active, m_run)
        self.assertFalse(shadowed)

        # Stacked /run overmount (systemd 239/249/252).
        m_host_run = Mount(20, 10, "0:24", "/", "/run", ["rw", "nosuid"], "tmpfs")
        m_priv_run = Mount(55, 20, "0:99", "/", "/run", ["ro", "nosuid"], "tmpfs")
        active, shadowed = self.mod.active_run_mount([m_root, m_host_run, m_priv_run], "worker")
        self.assertEqual(active, m_priv_run)
        self.assertTrue(shadowed)

        # Three-level stacked /run chain.
        m_top_run = Mount(77, 55, "0:101", "/", "/run", ["ro"], "tmpfs")
        active, shadowed = self.mod.active_run_mount([m_root, m_host_run, m_priv_run, m_top_run], "worker")
        self.assertEqual(active, m_top_run)
        self.assertTrue(shadowed)

        # Missing /run mount fails closed.
        with self.assertRaises(ValueError) as ctx:
            self.mod.active_run_mount([m_root], "worker")
        self.assertIn("missing /run mount", str(ctx.exception))

        # Two unchained /run mounts fail closed as ambiguous.
        m_ambig = Mount(66, 10, "0:99", "/", "/run", ["ro"], "tmpfs")
        with self.assertRaises(ValueError) as ctx:
            self.mod.active_run_mount([m_root, m_host_run, m_ambig], "worker")
        self.assertIn("ambiguous active /run mount", str(ctx.exception))

    def test_is_private_systemd_helper_mount(self):
        Mount = self.mod.Mount
        unit = "isg-compute@1-1000-0.service"
        init_dev = "0:24"

        # systemd 255/257: /run/systemd/incoming bound from /systemd/propagate/<unit> on init_run_dev.
        propagate_ok = Mount(100, 55, init_dev, "/systemd/propagate/" + unit,
                             "/run/systemd/incoming", ["ro", "nosuid"], "tmpfs")
        self.assertTrue(self.mod.is_private_systemd_helper_mount(propagate_ok, init_dev, unit_name=unit))
        self.assertTrue(self.mod.is_private_systemd_helper_mount(propagate_ok, init_dev, unit_name=None))

        # Foreign unit propagation must be rejected!
        propagate_other = Mount(101, 55, init_dev, "/systemd/propagate/isg-compute@other.service",
                                "/run/systemd/incoming", ["ro", "nosuid"], "tmpfs")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(propagate_other, init_dev, unit_name=unit))

        propagate_non_isg = Mount(102, 55, init_dev, "/systemd/propagate/sshd.service",
                                  "/run/systemd/incoming", ["ro", "nosuid"], "tmpfs")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(propagate_non_isg, init_dev, unit_name=None))

        # Detached tmpfs incoming on /run/host/incoming or /run/systemd/incoming is allowed when ro.
        detached_incoming = Mount(103, 55, "0:120", "/", "/run/host/incoming", ["ro"], "tmpfs")
        self.assertTrue(self.mod.is_private_systemd_helper_mount(detached_incoming, init_dev, unit_name=unit))

        # Host /run root exposed at /run/systemd/incoming must be rejected!
        host_leak = Mount(104, 55, init_dev, "/", "/run/systemd/incoming", ["ro"], "tmpfs")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(host_leak, init_dev, unit_name=unit))

        # Writable incoming or non-tmpfs incoming must be rejected.
        rw_incoming = Mount(105, 55, "0:120", "/", "/run/systemd/incoming", ["rw"], "tmpfs")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(rw_incoming, init_dev, unit_name=unit))
        ext4_incoming = Mount(106, 55, "8:1", "/systemd/propagate/" + unit,
                              "/run/systemd/incoming", ["ro"], "ext4")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(ext4_incoming, init_dev, unit_name=unit))

        # /run/credentials helper mounts (detached, credentials, inaccessible) allowed when ro tmpfs.
        for mount_point, dev, mroot, expected in (
            ("/run/credentials", "0:121", "/", True),
            ("/run/credentials/" + unit, init_dev, "/systemd/credentials/" + unit, True),
            ("/run/credentials/" + unit, init_dev, "/systemd/inaccessible/dir", True),
            ("/run/credentials", init_dev, "/", False),
            ("/run/credentials", "0:121", "/", True),
        ):
            entry = Mount(110, 55, dev, mroot, mount_point, ["ro"], "tmpfs")
            self.assertEqual(
                self.mod.is_private_systemd_helper_mount(entry, init_dev, unit_name=unit),
                expected,
            )

        # IPC paths are NEVER helper mounts, even if detached ro tmpfs.
        for ipc_path in ("/run/isg", "/run/isg/isgd.sock", "/run/isg-compute", "/run/isg-sim", "/run/dbus"):
            entry = Mount(120, 55, "0:130", "/", ipc_path, ["ro"], "tmpfs")
            self.assertFalse(self.mod.is_private_systemd_helper_mount(entry, init_dev, unit_name=unit))

        # Arbitrary /run child path is never a helper mount.
        other = Mount(121, 55, "0:130", "/", "/run/other", ["ro"], "tmpfs")
        self.assertFalse(self.mod.is_private_systemd_helper_mount(other, init_dev, unit_name=unit))

    def _run_isolation(self, init_lines, worker_lines, worker_ns=None, init_ns=None,
                       unit_name="isg-compute@1-1000-0.service", with_host_sim=False):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            init_proc = root / "proc" / "1"
            worker_proc = root / "proc" / "4242"
            host_root = root / "host"
            init_proc.mkdir(parents=True)
            worker_proc.mkdir(parents=True)
            host_root.mkdir(parents=True)
            if with_host_sim:
                (host_root / "run" / "isg-sim").mkdir(parents=True)
            (init_proc / "mountinfo").write_text("\n".join(init_lines) + "\n", encoding="utf-8")
            (worker_proc / "mountinfo").write_text("\n".join(worker_lines) + "\n", encoding="utf-8")

            w_ns = worker_ns or {"mnt": "mnt:[4026532200]", "net": "net:[4026532201]"}
            i_ns = init_ns or {"mnt": "mnt:[4026531840]", "net": "net:[4026531992]"}
            mapping = {
                str(worker_proc / "ns" / "mnt"): w_ns["mnt"],
                str(worker_proc / "ns" / "net"): w_ns["net"],
                str(init_proc / "ns" / "mnt"): i_ns["mnt"],
                str(init_proc / "ns" / "net"): i_ns["net"],
            }

            def fake_readlink(path):
                return mapping[str(path)]

            with mock.patch.object(self.mod.os, "readlink", side_effect=fake_readlink):
                return self.mod.check_namespace_isolation(
                    worker_proc, host_root=host_root, init_proc=init_proc, unit_name=unit_name
                )

    def test_check_namespace_isolation_systemd_239_249_252_stacked_overmount(self):
        init_lines = [
            mountinfo_line(10, 1, "8:1", "/", "/", "rw", "ext4"),
            mountinfo_line(20, 10, "0:24", "/", "/run", "rw,nosuid,nodev", "tmpfs"),
        ]
        worker_lines = [
            mountinfo_line(10, 1, "8:1", "/", "/", "ro", "ext4"),
            mountinfo_line(20, 10, "0:24", "/", "/run", "rw,nosuid,nodev", "tmpfs"),
            mountinfo_line(50, 20, "0:99", "/", "/run", "ro,nosuid,nodev", "tmpfs"),
            mountinfo_line(51, 50, "0:24", "/udev/data", "/run/udev/data", "ro,nosuid", "tmpfs"),
            mountinfo_line(52, 50, "0:24", "/systemd/inaccessible/dir", "/run/isg", "ro,nosuid", "tmpfs"),
            mountinfo_line(53, 50, "0:24", "/systemd/inaccessible/dir", "/run/isg-compute", "ro,nosuid", "tmpfs"),
            mountinfo_line(54, 50, "0:24", "/systemd/inaccessible/dir", "/run/dbus", "ro,nosuid", "tmpfs"),
        ]
        res = self._run_isolation(init_lines, worker_lines)
        self.assertTrue(res["mount_isolated"])
        self.assertTrue(res["net_isolated"])
        self.assertTrue(res["overmounted_run"])
        self.assertEqual(res["worker_run_dev"], "0:99")
        self.assertEqual(res["init_run_dev"], "0:24")
        self.assertEqual(res["masked_ipc_dirs"], ["/run/dbus", "/run/isg", "/run/isg-compute"])

    def test_check_namespace_isolation_systemd_255_257_detached_run_and_propagate(self):
        unit = "isg-compute@7-1000-0.service"
        init_lines = [
            mountinfo_line(10, 1, "8:1", "/", "/", "rw", "ext4"),
            mountinfo_line(20, 10, "0:24", "/", "/run", "rw,nosuid,nodev", "tmpfs"),
        ]
        worker_lines = [
            mountinfo_line(10, 1, "8:1", "/", "/", "ro", "ext4"),
            # Detached private /run (different dev 0:140, no shadowed parent /run).
            mountinfo_line(60, 10, "0:140", "/", "/run", "ro,nosuid,nodev", "tmpfs"),
            mountinfo_line(61, 60, "0:24", "/udev/data", "/run/udev/data", "ro,nosuid", "tmpfs"),
            mountinfo_line(62, 60, "0:24", "/systemd/propagate/" + unit,
                           "/run/systemd/incoming", "ro,nosuid", "tmpfs"),
            mountinfo_line(63, 60, "0:141", "/", "/run/host/incoming", "ro,nosuid", "tmpfs"),
            mountinfo_line(64, 60, "0:24", "/systemd/credentials/" + unit,
                           "/run/credentials/" + unit, "ro,nosuid", "tmpfs"),
        ]
        res = self._run_isolation(init_lines, worker_lines, unit_name=unit)
        self.assertTrue(res["overmounted_run"])
        self.assertEqual(res["worker_run_dev"], "0:140")
        self.assertIn("/run/systemd/incoming", res["run_children"])
        self.assertIn("/run/host/incoming", res["run_children"])

        # Foreign unit propagation in /run/systemd/incoming fails closed!
        bad_worker = list(worker_lines)
        bad_worker[3] = mountinfo_line(62, 60, "0:24", "/systemd/propagate/isg-compute@other.service",
                                       "/run/systemd/incoming", "ro,nosuid", "tmpfs")
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, bad_worker, unit_name=unit)
        self.assertIn("unexpected worker mount under /run", str(ctx.exception))

    def test_check_namespace_isolation_non_overmounted_run_and_mutations(self):
        init_lines = [
            mountinfo_line(10, 1, "8:1", "/", "/", "rw", "ext4"),
            mountinfo_line(20, 10, "0:24", "/", "/run", "rw,nosuid,nodev", "tmpfs"),
        ]
        base_worker = [
            mountinfo_line(10, 1, "8:1", "/", "/", "ro", "ext4"),
            mountinfo_line(20, 10, "0:24", "/", "/run", "ro,nosuid,nodev", "tmpfs"),
            mountinfo_line(21, 20, "0:24", "/udev/data", "/run/udev/data", "ro", "tmpfs"),
            mountinfo_line(22, 20, "0:24", "/systemd/inaccessible/dir", "/run/isg", "ro", "tmpfs"),
            mountinfo_line(23, 20, "0:24", "/systemd/inaccessible/dir", "/run/isg-compute", "ro", "tmpfs"),
            mountinfo_line(24, 20, "0:24", "/systemd/inaccessible/dir", "/run/dbus", "ro", "tmpfs"),
        ]

        # Passes without host /run/isg-sim when /run/isg, /run/isg-compute, /run/dbus are masked.
        res = self._run_isolation(init_lines, base_worker, with_host_sim=False)
        self.assertFalse(res["overmounted_run"])
        self.assertEqual(res["masked_ipc_dirs"], ["/run/dbus", "/run/isg", "/run/isg-compute"])

        # Fails when host /run/isg-sim exists but worker did not mask /run/isg-sim.
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, base_worker, with_host_sim=True)
        self.assertIn("/run/isg-sim", str(ctx.exception))

        # Passes when /run/isg-sim IS masked.
        with_sim_mask = base_worker + [
            mountinfo_line(25, 20, "0:24", "/systemd/inaccessible/dir", "/run/isg-sim", "ro", "tmpfs"),
        ]
        res_sim = self._run_isolation(init_lines, with_sim_mask, with_host_sim=True)
        self.assertIn("/run/isg-sim", res_sim["masked_ipc_dirs"])

        # Missing /run/dbus mask fails.
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, base_worker[:-1])
        self.assertIn("/run/dbus", str(ctx.exception))

        # Shared mnt or net namespace fails.
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, base_worker,
                                worker_ns={"mnt": "mnt:[4026531840]", "net": "net:[4026532201]"})
        self.assertIn("shares PID 1 mnt namespace", str(ctx.exception))

        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, base_worker,
                                worker_ns={"mnt": "mnt:[4026532200]", "net": "net:[4026531992]"})
        self.assertIn("shares PID 1 net namespace", str(ctx.exception))

        # Writable /run fails.
        rw_run = list(base_worker)
        rw_run[1] = mountinfo_line(20, 10, "0:24", "/", "/run", "rw,nosuid", "tmpfs")
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, rw_run)
        self.assertIn("not a read-only tmpfs mount", str(ctx.exception))

        # Writable /run/udev/data fails.
        rw_udev = list(base_worker)
        rw_udev[2] = mountinfo_line(21, 20, "0:24", "/udev/data", "/run/udev/data", "rw", "tmpfs")
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, rw_udev)
        self.assertIn("/run/udev/data mount is not read-only", str(ctx.exception))

        # Non-inaccessible mount at IPC path fails.
        bad_ipc = list(base_worker)
        bad_ipc[3] = mountinfo_line(22, 20, "0:24", "/isg", "/run/isg", "ro", "tmpfs")
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, bad_ipc)
        self.assertIn("non-inaccessible worker mount at IPC path", str(ctx.exception))

        # Unexpected mount under detached /run fails.
        overmount_extra = [
            mountinfo_line(10, 1, "8:1", "/", "/", "ro", "ext4"),
            mountinfo_line(60, 10, "0:140", "/", "/run", "ro,nosuid,nodev", "tmpfs"),
            mountinfo_line(61, 60, "0:24", "/docker.sock", "/run/docker.sock", "ro", "tmpfs"),
        ]
        with self.assertRaises(ValueError) as ctx:
            self._run_isolation(init_lines, overmount_extra)
        self.assertIn("unexpected worker mount under /run", str(ctx.exception))

    def test_service_identity_default_and_allow_video_group(self):
        def run_identity(allow_video_group=False, uid=990, gid=990, render=991,
                         admin=992, video=44, nss_groups=(990, 991)):
            groups = {
                "isg-compute": FakeGroup("isg-compute", gid),
                "render": FakeGroup("render", render),
                "isg-admin": FakeGroup("isg-admin", admin),
                "video": FakeGroup("video", video),
            }
            pw = FakePasswd("isg-compute", uid, gid)
            with mock.patch.object(self.mod.pwd, "getpwnam", return_value=pw), \
                 mock.patch.object(self.mod.grp, "getgrnam", side_effect=lambda name: groups[name]), \
                 mock.patch.object(self.mod.os, "getgrouplist", return_value=list(nss_groups), create=True):
                return self.mod.service_identity(allow_video_group=allow_video_group)

        # Default mode: returns video=None.
        self.assertEqual(run_identity(allow_video_group=False), (990, 990, 991, None))
        # NSS with only primary group is also valid.
        self.assertEqual(run_identity(allow_video_group=False, nss_groups=(990,)), (990, 990, 991, None))

        # Opt-in video drop-in mode: returns video GID while NSS MUST stay render-only.
        self.assertEqual(run_identity(allow_video_group=True, nss_groups=(990, 991)), (990, 990, 991, 44))

        # Rogue video group membership in NSS fails BOTH default and --allow-video-group modes!
        for flag in (False, True):
            with self.assertRaises(ValueError) as ctx:
                run_identity(allow_video_group=flag, nss_groups=(990, 991, 44))
            self.assertIn("unexpected NSS supplementary groups", str(ctx.exception))

        # Root UID fails.
        with self.assertRaises(ValueError) as ctx:
            run_identity(uid=0)
        self.assertIn("invalid compute service account", str(ctx.exception))

        # Colliding GIDs fail.
        with self.assertRaises(ValueError) as ctx:
            run_identity(render=992, admin=992)
        self.assertIn("must be distinct", str(ctx.exception))

        # Colliding video GID fails in allow_video_group=True mode.
        with self.assertRaises(ValueError) as ctx:
            run_identity(allow_video_group=True, video=991)
        self.assertIn("must be distinct", str(ctx.exception))
        with self.assertRaises(ValueError) as ctx:
            run_identity(allow_video_group=True, video=0)
        self.assertIn("must be distinct", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
