#!/usr/bin/env python3
"""Plan, verify or run one offline baseline -> candidate -> baseline rehearsal."""

import argparse
import hashlib
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parent.parent
TARGETS = ("rocky8", "rocky9", "rocky10", "ubuntu24.04")
DEFAULT_BASELINE_VERSION = "0.4.0"
KNOWN_BASELINES = {
    "0.3.0": {
        "sha256sums": "90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0",
        "ctl_sha256": "30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c",
        "ctl_env": "ISG_V03_CTL",
    },
    "0.4.0": {
        "sha256sums": "6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9",
        "ctl_sha256": "20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742",
        "ctl_env": "ISG_V04_CTL",
    },
}
VERSION_RE = re.compile(r"^[0-9]+(?:\.[0-9]+)+(?:[+~.][a-zA-Z0-9.]+)?$")
HEX64_RE = re.compile(r"[0-9a-f]{64}")
# In the release manifest's order.
MEMBERS = ("usr/sbin/isgd", "usr/bin/isgctl", "usr/bin/isg-sim", "usr/bin/isg-gui",
           "usr/libexec/isg/isg-compute-worker")
BINARIES = tuple(member.rsplit("/", 1)[1] for member in MEMBERS)


def validate_version(value, label="version"):
    if not isinstance(value, str) or not VERSION_RE.fullmatch(value) or ".." in value or value.endswith("."):
        raise ValueError("invalid {}: {!r}".format(label, value))
    return value


def version_major_minor(value):
    value = validate_version(value, "version")
    match = re.match(r"^([0-9]+)\.([0-9]+)(?:\.|$|[+~])", value)
    if not match:
        raise ValueError("cannot parse major.minor from version: {!r}".format(value))
    return int(match.group(1)), int(match.group(2))


def validate_sha256(value, label="SHA-256"):
    if not isinstance(value, str) or not HEX64_RE.fullmatch(value):
        raise ValueError("invalid {} (expected 64 lowercase hex digits): {!r}".format(label, value))
    return value


def regular(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError("expected a regular file: " + str(path))
    return path


def workspace_version(repo_root=ROOT):
    cargo_toml = Path(repo_root) / "Cargo.toml"
    in_section = False
    found = []
    for raw_line in regular(cargo_toml).read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            header = re.fullmatch(r"\[\s*([^\[\]]+?)\s*\](?:\s*#.*)?", line)
            in_section = bool(header and header.group(1) == "workspace.package")
            continue
        if in_section:
            match = re.fullmatch(r'version\s*=\s*(?:"([^"\r\n]+)"|\'([^\'\r\n]+)\')(?:\s*#.*)?', line)
            if match:
                found.append(match.group(1) if match.group(1) is not None else match.group(2))
    if len(found) != 1:
        raise ValueError("cannot determine unique [workspace.package].version from " + str(cargo_toml))
    return validate_version(found[0], "workspace version")


def resolve_baseline(baseline_version, baseline_sha256=None, old_ctl_sha256=None):
    baseline_version = validate_version(baseline_version, "baseline version")
    known = KNOWN_BASELINES.get(baseline_version)
    if baseline_sha256 is not None:
        manifest_sha = validate_sha256(baseline_sha256, "--baseline-sha256")
    elif known is not None:
        manifest_sha = known["sha256sums"]
    else:
        raise ValueError("unknown baseline version {} requires --baseline-sha256".format(baseline_version))
    if old_ctl_sha256 is not None:
        ctl_sha = validate_sha256(old_ctl_sha256, "--old-ctl-sha256")
    elif known is not None:
        ctl_sha = known["ctl_sha256"]
    else:
        raise ValueError("unknown baseline version {} requires --old-ctl-sha256".format(baseline_version))
    ctl_env = known["ctl_env"] if known is not None else None
    return manifest_sha, ctl_sha, ctl_env


def kind_of(target):
    return "deb" if target == "ubuntu24.04" else "rpm"


def mode_of(target):
    return "--systemd" if target == "ubuntu24.04" else "--enforcing"


def pair_names(kind, version, labelled=True):
    version = validate_version(version, "package version")
    if kind == "rpm":
        suffix = "-{}-1.el8.x86_64.rpm".format(version)
    else:
        suffix = "_{}-1_{}amd64.deb".format(version, "ubuntu24.04_" if labelled else "")
    return ("isg" + suffix, "isg-gui" + suffix)


def digest(stream):
    result = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        result.update(chunk)
    return result.hexdigest()


def file_digest(path):
    with regular(path).open("rb") as stream:
        return digest(stream)


def verify_baseline(directory, kinds, baseline_version=DEFAULT_BASELINE_VERSION, baseline_sha256=None):
    baseline_version = validate_version(baseline_version, "baseline version")
    if baseline_sha256 is None:
        if baseline_version not in KNOWN_BASELINES:
            raise ValueError("unknown baseline version {} requires --baseline-sha256".format(baseline_version))
        baseline_sha256 = KNOWN_BASELINES[baseline_version]["sha256sums"]
    else:
        baseline_sha256 = validate_sha256(baseline_sha256, "baseline SHA256SUMS digest")
    manifest = regular(directory / "SHA256SUMS").read_bytes()
    if hashlib.sha256(manifest).hexdigest() != baseline_sha256:
        raise ValueError("official v{} SHA256SUMS digest mismatch: {}".format(baseline_version, directory))
    print("Official v{} SHA256SUMS verified: {}".format(baseline_version, baseline_sha256), flush=True)
    lines = manifest.splitlines()
    pairs = {}
    for kind in kinds:
        pairs[kind] = [directory / name for name in pair_names(kind, baseline_version)]
        for path in pairs[kind]:
            line = "{}  {}".format(file_digest(path), path.name)
            if lines.count(line.encode("ascii")) != 1:
                raise ValueError("v{} file differs from the official manifest: {}".format(baseline_version, path))
            print("v{} verified  {}".format(baseline_version, line), flush=True)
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


def candidate_pair(directory, kind, candidate_version=None):
    if candidate_version is None:
        candidate_version = workspace_version()
    candidate_version = validate_version(candidate_version, "candidate version")
    named = [directory / n for n in pair_names(kind, candidate_version)]
    if kind == "deb":
        plain = [directory / n for n in pair_names(kind, candidate_version, labelled=False)]
        if any(os.path.lexists(str(p)) for p in plain):
            if any(os.path.lexists(str(p)) for p in named):
                raise ValueError("stage one Ubuntu 24.04 pair, with either build names or release names")
            named = plain
    for path in named:
        with regular(path).open("rb") as stream:
            magic = b"!<arch>\n" if kind == "deb" else b"\xed\xab\xee\xdb"
            if stream.read(len(magic)) != magic:
                raise ValueError("invalid {} archive: {}".format(kind, path))
        print("v{} staged    {}  {}".format(candidate_version, file_digest(path), path.name), flush=True)
    return named


def parse_sha256sums(manifest_path, label="SHA256SUMS"):
    raw = regular(manifest_path).read_bytes()
    if not raw:
        raise ValueError("empty {} manifest: {}".format(label, manifest_path))
    try:
        text = raw.decode("ascii")
    except UnicodeDecodeError:
        raise ValueError("non-ASCII {} manifest: {}".format(label, manifest_path))
    entries = {}
    for line in text.splitlines(keepends=True):
        match = re.fullmatch(r"([0-9a-f]{64})  ([^\s/\\]+)\n", line)
        if not match:
            raise ValueError("malformed {} entry in {}".format(label, manifest_path))
        digest_hex, name = match.groups()
        if name in entries:
            raise ValueError("duplicate {} entry for {} in {}".format(label, name, manifest_path))
        entries[name] = digest_hex
    return hashlib.sha256(raw).hexdigest(), entries


def verify_candidate_manifest(manifest_path, candidate_paths, candidate_version):
    candidate_version = validate_version(candidate_version, "candidate version")
    manifest_digest, entries = parse_sha256sums(Path(manifest_path), "candidate SHA256SUMS")
    print("Candidate v{} SHA256SUMS verified: {} ({})".format(
        candidate_version, manifest_digest, manifest_path), flush=True)
    for path in candidate_paths:
        expected = entries.get(path.name)
        if expected is None:
            raise ValueError("candidate v{} file missing from manifest {}: {}".format(
                candidate_version, manifest_path, path.name))
        actual = file_digest(path)
        if actual != expected:
            raise ValueError("candidate v{} file differs from manifest {}: {}".format(
                candidate_version, manifest_path, path))
        print("v{} manifest  {}  {}".format(candidate_version, actual, path.name), flush=True)
    return manifest_digest


def shell_line(args):
    return " ".join(shlex.quote(str(arg)) for arg in args)


def package_command(target, bindir, candidate, previous):
    return (["bash", "scripts/test-package.sh", kind_of(target), str(bindir)]
            + [str(p) for p in candidate]
            + ["--upgrade-from", str(previous[0]), "--upgrade-from-gui", str(previous[1]), mode_of(target)])


def plan(args, targets, script_label="scripts/rehearse-release.py",
         default_candidate=None, default_baseline=DEFAULT_BASELINE_VERSION,
         include_versions_in_plan=True):
    print("Offline guest rehearsal: official v{} -> candidate v{} -> official v{}".format(
        args.baseline_version, args.candidate_version, args.baseline_version))
    print("Official SHA256SUMS: " + args.baseline_sha256)
    print("Release SHA256SUMS: " + ", ".join(BINARIES + ("BUILD-INFO",)))
    version_flags = []
    if include_versions_in_plan or args.candidate_version != default_candidate:
        version_flags.extend(["--candidate-version", args.candidate_version])
    if include_versions_in_plan or args.baseline_version != default_baseline:
        version_flags.extend(["--baseline-version", args.baseline_version])
    if getattr(args, "baseline_sha256_explicit", False):
        version_flags.extend(["--baseline-sha256", args.baseline_sha256])
    if getattr(args, "old_ctl_sha256_explicit", False):
        version_flags.extend(["--old-ctl-sha256", args.old_ctl_sha256])
    for target in targets:
        kind = kind_of(target)
        paths = list(version_flags) + [
            "--release-dir", args.release_dir,
            "--baseline-dir", args.baseline_dir,
            "--" + kind + "-dir", getattr(args, kind + "_dir"),
        ]
        if getattr(args, "candidate_sha256", None):
            paths.extend(["--candidate-sha256", args.candidate_sha256])
        if args.installed_scope_test_bin:
            paths.extend(["--installed-scope-test-bin", args.installed_scope_test_bin])
        cmd = ["python3", "-B", script_label]
        print("\n{} ({}, {})".format(target, kind, mode_of(target)))
        print("  " + shell_line(cmd + ["--preflight", "--target", target] + paths))
        print("  " + shell_line(["sudo"] + cmd + ["--run", "--target", target] + paths
                                 + ["--work-dir", args.work_dir]))
        transaction = package_command(target, "VERIFIED_RELEASE",
                                      list(pair_names(kind, args.candidate_version)),
                                      list(pair_names(kind, args.baseline_version)))
        env_prefix = ["env", "ISG_PACKAGE_OFFLINE=1"]
        if args.installed_scope_test_bin:
            env_prefix.append("ISG_INSTALLED_SCOPE_TEST_BIN=" + args.installed_scope_test_bin)
        print("  after staging: " + shell_line(env_prefix + transaction))
    print("\nEach --run checks check-elf.sh and check-package-split.py, compares package payloads,")
    if args.ctl_env:
        print("runs tests/v04_e2e.py with ISG_BINDIR and an extracted official {}, then".format(args.ctl_env))
    else:
        print("verifies the extracted v{} isgctl digest and runs tests/v04_e2e.py with ISG_BINDIR, then".format(
            args.baseline_version))
    print("runs ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh with --upgrade-from and --upgrade-from-gui.")


def guest_version(target):
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        raise ValueError("native execution requires an x86_64 Linux guest")
    fields = {}
    for line in Path("/etc/os-release").read_text(encoding="utf-8").splitlines():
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
    if Path("/proc/1/comm").read_text(encoding="utf-8").strip() != "systemd" or not os.path.samefile("/", "/proc/1/root"):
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


def native_pair(kind, pair, candidate_version=None):
    if candidate_version is None:
        candidate_version = workspace_version()
    candidate_version = validate_version(candidate_version, "candidate version")
    for name, path in zip(("isg", "isg-gui"), pair):
        if kind == "rpm":
            cmd = ["rpm", "-qp", "--queryformat", "%{NAME} %{VERSION}-%{RELEASE} %{ARCH}", str(path)]
            expected = "{} {}-1.el8 x86_64".format(name, candidate_version)
        else:
            cmd = ["dpkg-deb", "-W", "--showformat=${Package} ${Version} ${Architecture}", str(path)]
            expected = "{} {}-1 amd64".format(name, candidate_version)
        if subprocess.check_output(cmd, universal_newlines=True).strip() != expected:
            raise ValueError("unexpected native package identity for " + str(path))
    subprocess.check_call(
        [sys.executable, "-B", "scripts/check-package-split.py", kind] + [str(p) for p in pair],
        cwd=str(ROOT),
    )


def package_member(kind, path, member, destination=None):
    # Select a fixed member and stream it to stdout. No package scripts or archive paths run.
    commands = {"rpm": 'rpm2cpio "$1" | cpio --quiet -i --to-stdout "$2"',
                "deb": 'dpkg-deb --fsys-tarfile "$1" | tar -xOf - "$2"'}
    argv = ["bash", "-o", "pipefail", "-c", commands[kind], "isg-member", str(path), "./" + member]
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


def run_guest(args, release, old, current, run_prefix=None):
    target = args.target
    kind = kind_of(target)
    prefix_tag = run_prefix or ("isg-v" + args.candidate_version)
    evidence = Path(tempfile.mkdtemp(prefix="{}-{}-".format(prefix_tag, target),
                                     dir=str(args.work_dir))).resolve()
    print("Rehearsal evidence: " + str(evidence), flush=True)
    # Root isgd verifies the worker and its ancestors. Keep execution independent of
    # tester-owned inputs/evidence. QA accounts must be able to traverse the release.
    with tempfile.TemporaryDirectory(prefix="{}-bin-{}-".format(prefix_tag, target), dir="/var/tmp") as tmp:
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
        previous = verify_baseline(packages, [kind], args.baseline_version, args.baseline_sha256)[kind]
        candidate = [packages / p.name for p in current]
        candidate_manifest = getattr(args, "candidate_sha256", None)
        if candidate_manifest:
            copied_manifest = packages / "CANDIDATE-SHA256SUMS"
            shutil.copyfile(str(regular(Path(candidate_manifest))), str(copied_manifest))
            verify_candidate_manifest(copied_manifest, candidate, args.candidate_version)
        subprocess.check_call(["bash", "scripts/check-elf.sh", str(bindir)], cwd=str(ROOT))
        native_pair(kind, candidate, args.candidate_version)
        for name, member in zip(BINARIES, MEMBERS):
            package = candidate[1] if name == "isg-gui" else candidate[0]
            if package_member(kind, package, member) != hashes[name]:
                raise ValueError("candidate payload differs from verified release: " + member)
        if kind == "deb":
            # Noble uses /usr/lib; Jammy build outputs have the same unsuffixed filenames.
            deb_payloads = [
                ("usr/lib/systemd/system/isg-compute.socket", "systemd/isg-compute.socket"),
                ("usr/lib/systemd/system/isg-compute@.service", "systemd/isg-compute@.service"),
                ("usr/lib/udev/rules.d/70-isg.rules", "udev/70-isg.rules"),
            ]
            if version_major_minor(args.candidate_version) >= (0, 5):
                deb_payloads.append(
                    ("usr/share/isg/compute-video-group.conf", "systemd/compute-video-group.conf")
                )
            for member, source in deb_payloads:
                if package_member(kind, candidate[0], member) != file_digest(ROOT / "packaging" / source):
                    raise ValueError("candidate differs from the Ubuntu 24.04 vendor payload: " + member)
        cli = trusted / ("isgctl-v" + args.baseline_version)
        if package_member(kind, previous[0], "usr/bin/isgctl", cli) != args.old_ctl_sha256:
            raise ValueError("extracted official v{} isgctl digest mismatch".format(args.baseline_version))
        cli.chmod(0o755)
        env = dict(os.environ, LC_ALL="C", TMPDIR=tmp, TMP=tmp, TEMP=tmp, PYTHONDONTWRITEBYTECODE="1")
        e2e_env = dict(env, ISG_BINDIR=str(bindir))
        for entry in KNOWN_BASELINES.values():
            e2e_env.pop(entry["ctl_env"], None)
        if args.ctl_env:
            e2e_env[args.ctl_env] = str(cli)
        logged([sys.executable, "-B", "tests/v04_e2e.py"], e2e_env, evidence / "v04-e2e.log")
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


def build_parser(default_candidate=None, default_baseline=DEFAULT_BASELINE_VERSION, description=None):
    parser = argparse.ArgumentParser(description=description or __doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--plan", action="store_true", help="print guest commands, the default")
    modes.add_argument("--preflight", action="store_true", help="verify staged files without native tools or guests")
    modes.add_argument("--run", action="store_true", help="run destructive package tests in one fresh native VM")
    parser.add_argument("--target", choices=TARGETS, action="append",
                        help="default: all four for plan/preflight; required for --run")
    parser.add_argument("--candidate-version", default=None,
                        help="candidate release version (default: {})".format(
                            default_candidate if default_candidate is not None else "Cargo.toml workspace version"))
    parser.add_argument("--baseline-version", default=default_baseline,
                        help="published baseline release version (default: {})".format(default_baseline))
    parser.add_argument("--baseline-sha256", default=None,
                        help="expected SHA-256 of baseline SHA256SUMS (auto-filled for known baselines)")
    parser.add_argument("--old-ctl-sha256", default=None,
                        help="expected SHA-256 of extracted baseline isgctl (auto-filled for known baselines)")
    parser.add_argument("--release-dir", "--bundle-dir", dest="release_dir", default=None,
                        help="five-ELF release directory (default: /staging/v<candidate>/bundle)")
    parser.add_argument("--rpm-dir", default=None,
                        help="directory with the candidate EL8 RPM pair (default: /staging/v<candidate>/rpm)")
    parser.add_argument("--deb-dir", default=None,
                        help="directory with the candidate Noble DEB pair (default: /staging/v<candidate>/deb)")
    parser.add_argument("--baseline-dir", default=None,
                        help="published baseline SHA256SUMS and packages (default: /staging/v<baseline>)")
    parser.add_argument("--work-dir", "--out-dir", dest="work_dir", default="/var/tmp",
                        help="existing parent for guest evidence; each run creates a directory")
    parser.add_argument("--candidate-sha256", default=None,
                        help="optional SHA256SUMS manifest path to verify staged candidate RPM/DEB files")
    parser.add_argument("--installed-scope-test-bin",
                        help="optional compiled isgd test binary passed via ISG_INSTALLED_SCOPE_TEST_BIN")
    return parser


def main(argv=None, default_candidate=None, default_baseline=DEFAULT_BASELINE_VERSION,
         script_label="scripts/rehearse-release.py", lock_path=None, run_prefix=None,
         include_versions_in_plan=True, description=None):
    parser = build_parser(default_candidate=default_candidate,
                          default_baseline=default_baseline,
                          description=description)
    args = parser.parse_args(argv)
    if args.target and len(args.target) != 1:
        parser.error("select only one --target")
    args.target = args.target[0] if args.target else None
    targets = (args.target,) if args.target else TARGETS

    if args.candidate_version is None:
        args.candidate_version = default_candidate if default_candidate is not None else workspace_version()
    args.candidate_version = validate_version(args.candidate_version, "candidate version")
    args.baseline_version = validate_version(args.baseline_version, "baseline version")
    if args.candidate_version == args.baseline_version:
        raise ValueError("candidate version and baseline version must differ: " + args.candidate_version)

    args.baseline_sha256_explicit = args.baseline_sha256 is not None
    args.old_ctl_sha256_explicit = args.old_ctl_sha256 is not None
    args.baseline_sha256, args.old_ctl_sha256, args.ctl_env = resolve_baseline(
        args.baseline_version, args.baseline_sha256, args.old_ctl_sha256
    )

    if args.release_dir is None:
        args.release_dir = "/staging/v{}/bundle".format(args.candidate_version)
    if args.rpm_dir is None:
        args.rpm_dir = "/staging/v{}/rpm".format(args.candidate_version)
    if args.deb_dir is None:
        args.deb_dir = "/staging/v{}/deb".format(args.candidate_version)
    if args.baseline_dir is None:
        args.baseline_dir = "/staging/v{}".format(args.baseline_version)

    if not (args.preflight or args.run):
        plan(args, targets, script_label=script_label,
             default_candidate=default_candidate,
             default_baseline=default_baseline,
             include_versions_in_plan=include_versions_in_plan)
        return
    if args.run:
        if not args.target:
            parser.error("--run requires exactly one --target")
        fresh_guest(args.target)
    kinds = sorted({kind_of(t) for t in targets})
    old = verify_baseline(Path(args.baseline_dir), kinds, args.baseline_version, args.baseline_sha256)
    release = Path(args.release_dir)
    verify_release(release)
    if args.installed_scope_test_bin:
        scope_path = Path(args.installed_scope_test_bin)
        print("Scope test ELF   {}  {}".format(
            verify_elf(scope_path, str(scope_path)), scope_path.name), flush=True)
    current = {kind: candidate_pair(Path(getattr(args, kind + "_dir")), kind, args.candidate_version)
               for kind in kinds}
    if args.candidate_sha256:
        staged_paths = [path for kind in kinds for path in current[kind]]
        verify_candidate_manifest(Path(args.candidate_sha256), staged_paths, args.candidate_version)
    if args.run:
        kind = kind_of(args.target)
        # All invocations in a guest, across source trees and evidence directories,
        # share the package database. The kernel releases flock when the process exits.
        import fcntl
        guest_lock = lock_path or "/run/isg-v{}-rehearsal.lock".format(args.candidate_version)
        descriptor = os.open(guest_lock, os.O_CREAT | os.O_WRONLY | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, "w") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise ValueError("another package rehearsal is already running in this guest")
            run_guest(args, release, old[kind], current[kind], run_prefix=run_prefix)
    else:
        print("Portable preflight complete. Native ABI, package metadata/payloads and runtime are checked by --run.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit("release rehearsal: {}".format(exc))
