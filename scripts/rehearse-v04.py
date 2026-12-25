"""Plan, verify or run one offline v0.3.0 -> v0.4.0 -> v0.3.0 rehearsal."""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parent.parent
TARGETS = ("rocky8", "rocky9", "rocky10", "ubuntu24.04")
BASELINE_SHA256 = "90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0"
OLD_CTL_SHA256 = "30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c"
# In the release manifest's order.
MEMBERS = ("usr/sbin/isgd", "usr/bin/isgctl", "usr/bin/isg-sim", "usr/bin/isg-gui",
           "usr/libexec/isg/isg-compute-worker")
BINARIES = tuple(member.rsplit("/", 1)[1] for member in MEMBERS)


def kind_of(target):
    return "deb" if target == "ubuntu24.04" else "rpm"


def mode_of(target):
    return "--systemd" if target == "ubuntu24.04" else "--enforcing"


def pair_names(kind, version, labelled=True):
    if kind == "rpm":
        suffix = "-{}-1.el8.x86_64.rpm".format(version)
    else:
        suffix = "_{}-1_{}amd64.deb".format(version, "ubuntu24.04_" if labelled else "")
    return ("isg" + suffix, "isg-gui" + suffix)


def regular(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError("expected a regular file: " + str(path))
    return path


def digest(stream):
    result = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        result.update(chunk)
    return result.hexdigest()


def file_digest(path):
    with regular(path).open("rb") as stream:
        return digest(stream)


def verify_baseline(directory, kinds):
    manifest = regular(directory / "SHA256SUMS").read_bytes()
    if hashlib.sha256(manifest).hexdigest() != BASELINE_SHA256:
        raise ValueError("official v0.3.0 SHA256SUMS digest mismatch: " + str(directory))
    print("Official v0.3.0 SHA256SUMS verified: " + BASELINE_SHA256, flush=True)
    lines = manifest.splitlines()
    pairs = {}
    for kind in kinds:
        pairs[kind] = [directory / name for name in pair_names(kind, "0.3.0")]
        for path in pairs[kind]:
            line = "{}  {}".format(file_digest(path), path.name)
            if lines.count(line.encode("ascii")) != 1:
                raise ValueError("v0.3.0 file differs from the official manifest: " + str(path))
            print("v0.3.0 verified  " + line, flush=True)
    return pairs


def verify_elf(path, label):
    with regular(path).open("rb") as stream:
        header = stream.read(20)
    if (header[:7] != b"\x7fELF\x02\x01\x01" or header[16:18] not in (b"\x02\0", b"\x03\0")
            or header[18:20] != b"\x3e\0"):
        raise ValueError("expected an x86-64 ELF program: " + label)
    return file_digest(path)


def verify_release(directory):
    lines = regular(directory / "SHA256SUMS").read_bytes().splitlines(keepends=True)
    names = BINARIES + ("BUILD-INFO",)
    if len(lines) != len(names):
        raise ValueError("release SHA256SUMS must cover five ELFs and BUILD-INFO")
    hashes = {}
    for line, name in zip(lines, names):
        path = directory / name
        value = verify_elf(path, name) if name in BINARIES else file_digest(path)
        if line != "{}  {}\n".format(value, name).encode("ascii"):
            raise ValueError("release SHA256SUMS entry differs for " + name)
        hashes[name] = value
    print("Verified release SHA256SUMS for {} and BUILD-INFO.".format(", ".join(BINARIES)), flush=True)
    return hashes


def candidate_pair(directory, kind):
    named = [directory / n for n in pair_names(kind, "0.4.0")]
    if kind == "deb":
        plain = [directory / n for n in pair_names(kind, "0.4.0", labelled=False)]
        if any(os.path.lexists(str(p)) for p in plain):
            if any(os.path.lexists(str(p)) for p in named):
                raise ValueError("stage one Ubuntu 24.04 pair, with either build names or release names")
            named = plain
    for path in named:
        with regular(path).open("rb") as stream:
            magic = b"!<arch>\n" if kind == "deb" else b"\xed\xab\xee\xdb"
            if stream.read(len(magic)) != magic:
                raise ValueError("invalid {} archive: {}".format(kind, path))
        print("v0.4.0 staged    {}  {}".format(file_digest(path), path.name), flush=True)
    return named


def shell_line(args):
    return " ".join(shlex.quote(str(arg)) for arg in args)


def package_command(target, bindir, candidate, previous):
    return (["bash", "scripts/test-package.sh", kind_of(target), bindir] + candidate +
            ["--upgrade-from", previous[0], "--upgrade-from-gui", previous[1], mode_of(target)])


def plan(args, targets):
    print("Offline guest rehearsal: official v0.3.0 -> candidate v0.4.0 -> official v0.3.0")
    print("Official SHA256SUMS: " + BASELINE_SHA256)
    print("Release SHA256SUMS: " + ", ".join(BINARIES + ("BUILD-INFO",)))
    for target in targets:
        kind = kind_of(target)
        paths = ["--release-dir", args.release_dir, "--baseline-dir", args.baseline_dir,
                 "--" + kind + "-dir", getattr(args, kind + "_dir")]
        if args.installed_scope_test_bin:
            paths.extend(["--installed-scope-test-bin", args.installed_scope_test_bin])
        cmd = ["python3", "-B", "scripts/rehearse-v04.py"]
        print("\n{} ({}, {})".format(target, kind, mode_of(target)))
        print("  " + shell_line(cmd + ["--preflight", "--target", target] + paths))
        print("  " + shell_line(["sudo"] + cmd + ["--run", "--target", target] + paths
                                 + ["--work-dir", args.work_dir]))
        transaction = package_command(target, "VERIFIED_RELEASE", list(pair_names(kind, "0.4.0")),
                                      list(pair_names(kind, "0.3.0")))
        env_prefix = ["env", "ISG_PACKAGE_OFFLINE=1"]
        if args.installed_scope_test_bin:
            env_prefix.append("ISG_INSTALLED_SCOPE_TEST_BIN=" + args.installed_scope_test_bin)
        print("  after staging: " + shell_line(env_prefix + transaction))
    print("\nEach --run checks check-elf.sh and check-package-split.py, compares package payloads,")
    print("runs tests/v04_e2e.py with ISG_BINDIR and an extracted official ISG_V03_CTL, then")
    print("runs ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh with --upgrade-from and --upgrade-from-gui.")


def guest_version(target):
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise ValueError("native execution requires an x86_64 Linux guest")
    fields = {}
    for line in Path("/etc/os-release").read_text().splitlines():
        key, _, value = line.partition("=")
        if key in ("ID", "VERSION_ID"):
            fields[key], = shlex.split(value)
    family, version = fields.get("ID"), fields.get("VERSION_ID", "")
    actual = (family or "") + (version.split(".")[0] if family == "rocky" else version)
    if actual != target:
        raise ValueError("requested {} but this system is {} {}".format(target, family, version))
    return version


def fresh_guest(target):
    guest_version(target)
    if os.geteuid() != 0:
        raise ValueError("--run requires root inside the selected disposable VM")
    if Path("/proc/1/comm").read_text().strip() != "systemd" or not os.path.samefile("/", "/proc/1/root"):
        raise ValueError("--run requires the guest's booted systemd as PID 1")
    if (subprocess.call(["systemd-detect-virt", "--quiet", "--container"]) != 1 or
            subprocess.call(["systemd-detect-virt", "--quiet", "--vm"]) != 0):
        raise ValueError("--run requires a full VM")
    if kind_of(target) == "rpm" and subprocess.check_output(["getenforce"]).strip() != b"Enforcing":
        raise ValueError("Rocky rehearsal requires SELinux Enforcing")
    inventory = (["rpm", "-qa", "--queryformat", "%{NAME}\n"] if kind_of(target) == "rpm"
                 else ["dpkg-query", "-W", "-f=${Package}\n"])
    packages = subprocess.check_output(inventory, universal_newlines=True).splitlines()
    if {"isg", "isg-gui"}.intersection(packages) or any(os.path.lexists("/" + name) for name in MEMBERS):
        raise ValueError("--run requires a fresh VM without ISG package records or installed programs")


def native_pair(kind, pair):
    for name, path in zip(("isg", "isg-gui"), pair):
        if kind == "rpm":
            cmd = ["rpm", "-qp", "--queryformat", "%{NAME} %{VERSION}-%{RELEASE} %{ARCH}", path]
            expected = name + " 0.4.0-1.el8 x86_64"
        else:
            cmd = ["dpkg-deb", "-W", "--showformat=${Package} ${Version} ${Architecture}", path]
            expected = name + " 0.4.0-1 amd64"
        if subprocess.check_output(cmd, universal_newlines=True).strip() != expected:
            raise ValueError("unexpected native package identity for " + str(path))
    subprocess.check_call([sys.executable, "-B", "scripts/check-package-split.py", kind] + pair, cwd=str(ROOT))


def package_member(kind, path, member, destination=None):
    # Select a fixed member and stream it to stdout. No package scripts or archive paths run.
    commands = {"rpm": 'rpm2cpio "$1" | cpio --quiet -i --to-stdout "$2"',
                "deb": 'dpkg-deb --fsys-tarfile "$1" | tar -xOf - "$2"'}
    argv = ["bash", "-o", "pipefail", "-c", commands[kind], "isg-member", path, "./" + member]
    with subprocess.Popen(argv, stdout=subprocess.PIPE) as process:
        if destination is None:
            value = digest(process.stdout)
        else:
            with destination.open("xb") as out:
                shutil.copyfileobj(process.stdout, out)
            value = file_digest(destination)
        if process.wait():
            raise ValueError("cannot read {} from {}".format(member, path))
    return value


def logged(cmd, env, path):
    print("Running {}\nLog: {}".format(shell_line(cmd), path), flush=True)
    with path.open("xb") as log, subprocess.Popen(cmd, cwd=str(ROOT), env=env, stdout=subprocess.PIPE,
                                                stderr=subprocess.STDOUT) as process:
        for line in process.stdout:
            log.write(line)
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
        if process.wait():
            raise subprocess.CalledProcessError(process.returncode, cmd)


def run_guest(args, release, old, current):
    target = args.target
    kind = kind_of(target)
    evidence = Path(tempfile.mkdtemp(prefix="isg-v04-{}-".format(target), dir=args.work_dir)).resolve()
    print("Rehearsal evidence: " + str(evidence), flush=True)
    # Root isgd verifies the worker and its ancestors. Keep execution independent of
    # tester-owned inputs/evidence. QA accounts must be able to traverse the release.
    with tempfile.TemporaryDirectory(prefix="isg-v04-bin-{}-".format(target), dir="/var/tmp") as tmp:
        trusted = Path(tmp)
        trusted.chmod(0o755)
        bindir = trusted / "release"
        bindir.mkdir()
        bindir.chmod(0o755)
        for name in BINARIES + ("BUILD-INFO", "SHA256SUMS"):
            shutil.copyfile(str(regular(release / name)), str(bindir / name))
            (bindir / name).chmod(0o755 if name in BINARIES else 0o644)
        hashes = verify_release(bindir)
        packages = trusted / "packages"
        packages.mkdir(mode=0o700)
        for path in old + current + [Path(args.baseline_dir) / "SHA256SUMS"]:
            shutil.copyfile(str(regular(path)), str(packages / path.name))
        previous = verify_baseline(packages, [kind])[kind]
        candidate = [packages / p.name for p in current]
        subprocess.check_call(["bash", "scripts/check-elf.sh", bindir], cwd=str(ROOT))
        native_pair(kind, candidate)
        for name, member in zip(BINARIES, MEMBERS):
            package = candidate[1] if name == "isg-gui" else candidate[0]
            if package_member(kind, package, member) != hashes[name]:
                raise ValueError("candidate payload differs from verified release: " + member)
        if kind == "deb":
            # Noble uses /usr/lib; Jammy build outputs have the same unsuffixed filenames.
            for vendor, source in (("systemd/system/isg-compute.socket", "systemd/isg-compute.socket"),
                                   ("udev/rules.d/70-isg.rules", "udev/70-isg.rules")):
                if package_member(kind, candidate[0], "usr/lib/" + vendor) != file_digest(ROOT / "packaging" / source):
                    raise ValueError("candidate differs from the Ubuntu 24.04 vendor payload: " + vendor)
        cli = trusted / "isgctl-v03"
        if package_member(kind, previous[0], "usr/bin/isgctl", cli) != OLD_CTL_SHA256:
            raise ValueError("extracted official v0.3.0 isgctl digest mismatch")
        cli.chmod(0o755)
        env = dict(os.environ, LC_ALL="C", TMPDIR=tmp, TMP=tmp, TEMP=tmp, PYTHONDONTWRITEBYTECODE="1")
        logged([sys.executable, "-B", "tests/v04_e2e.py"],
               dict(env, ISG_BINDIR=str(bindir), ISG_V03_CTL=str(cli)), evidence / "v04-e2e.log")
        pkg_env = dict(env, ISG_PACKAGE_OFFLINE="1", ISG_PACKAGE_AUDIT_DIR=str(evidence))
        if args.installed_scope_test_bin:
            scope_src = Path(args.installed_scope_test_bin)
            expected_scope = verify_elf(scope_src, "installed scope test binary")
            scope_copy = trusted / "isgd-scope-test"
            shutil.copyfile(str(scope_src), str(scope_copy))
            scope_copy.chmod(0o755)
            if file_digest(scope_copy) != expected_scope:
                raise ValueError("staged installed scope test binary digest mismatch")
            pkg_env["ISG_INSTALLED_SCOPE_TEST_BIN"] = str(scope_copy)
        logged(package_command(target, bindir, candidate, previous),
               pkg_env, evidence / "package-roundtrip.log")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--plan", action="store_true", help="print guest commands, the default")
    modes.add_argument("--preflight", action="store_true", help="verify staged files without native tools or guests")
    modes.add_argument("--run", action="store_true", help="run destructive package tests in one fresh native VM")
    parser.add_argument("--target", choices=TARGETS, action="append",
                        help="default: all four for plan/preflight; required for --run")
    parser.add_argument("--release-dir", default="/staging/v0.4.0/bundle", help="five-ELF v0.4 release directory")
    parser.add_argument("--rpm-dir", default="/staging/v0.4.0/rpm", help="directory with the candidate EL8 RPM pair")
    parser.add_argument("--deb-dir", default="/staging/v0.4.0/deb", help="directory with the candidate Noble DEB pair")
    parser.add_argument("--baseline-dir", default="/staging/v0.3.0", help="official v0.3.0 SHA256SUMS and selected packages")
    parser.add_argument("--work-dir", default="/var/tmp", help="existing parent for guest evidence; each run creates a directory")
    parser.add_argument("--installed-scope-test-bin",
                        help="optional compiled isgd test binary passed via ISG_INSTALLED_SCOPE_TEST_BIN")
    args = parser.parse_args()
    if args.target and len(args.target) != 1:
        parser.error("select only one --target")
    args.target = args.target[0] if args.target else None
    targets = (args.target,) if args.target else TARGETS
    if not (args.preflight or args.run):
        plan(args, targets)
        return
    if args.run:
        if not args.target:
            parser.error("--run requires exactly one --target")
        fresh_guest(args.target)
    kinds = sorted({kind_of(t) for t in targets})
    old = verify_baseline(Path(args.baseline_dir), kinds)
    release = Path(args.release_dir)
    verify_release(release)
    if args.installed_scope_test_bin:
        scope_path = Path(args.installed_scope_test_bin)
        print("Scope test ELF   {}  {}".format(
            verify_elf(scope_path, str(scope_path)), scope_path.name), flush=True)
    current = {kind: candidate_pair(Path(getattr(args, kind + "_dir")), kind) for kind in kinds}
    if args.run:
        kind = kind_of(args.target)
        # All invocations in a guest, across source trees and evidence directories,
        # share the package database. The kernel releases flock when the process exits.
        import fcntl
        descriptor = os.open("/run/isg-v04-rehearsal.lock", os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, "w") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise ValueError("another package rehearsal is already running in this guest")
            run_guest(args, release, old[kind], current[kind])
    else:
        print("Portable preflight complete. Native ABI, package metadata/payloads and runtime are checked by --run.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit("v0.4 rehearsal: {}".format(exc))
