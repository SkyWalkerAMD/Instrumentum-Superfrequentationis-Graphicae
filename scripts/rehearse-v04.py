"""Plan, verify or run one offline v0.3.0 -> v0.4.0 -> v0.3.0 rehearsal."""

import importlib.util
from pathlib import Path
import subprocess
import sys


def _load_release_module():
    path = Path(__file__).resolve().with_name("rehearse-release.py")
    spec = importlib.util.spec_from_file_location("isg_rehearse_release", str(path))
    if spec is None or spec.loader is None:
        raise ImportError("cannot load " + str(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


_RELEASE = _load_release_module()

ROOT = _RELEASE.ROOT
TARGETS = _RELEASE.TARGETS
KNOWN_BASELINES = _RELEASE.KNOWN_BASELINES
BASELINE_SHA256 = KNOWN_BASELINES["0.3.0"]["sha256sums"]
OLD_CTL_SHA256 = KNOWN_BASELINES["0.3.0"]["ctl_sha256"]
MEMBERS = _RELEASE.MEMBERS
BINARIES = _RELEASE.BINARIES

kind_of = _RELEASE.kind_of
mode_of = _RELEASE.mode_of
pair_names = _RELEASE.pair_names
regular = _RELEASE.regular
digest = _RELEASE.digest
file_digest = _RELEASE.file_digest
verify_elf = _RELEASE.verify_elf
verify_release = _RELEASE.verify_release
shell_line = _RELEASE.shell_line
package_command = _RELEASE.package_command
guest_version = _RELEASE.guest_version
fresh_guest = _RELEASE.fresh_guest
package_member = _RELEASE.package_member
logged = _RELEASE.logged


def verify_baseline(directory, kinds, baseline_version="0.3.0", baseline_sha256=None):
    if baseline_sha256 is None and baseline_version == "0.3.0":
        baseline_sha256 = BASELINE_SHA256
    return _RELEASE.verify_baseline(directory, kinds, baseline_version=baseline_version,
                                    baseline_sha256=baseline_sha256)


def candidate_pair(directory, kind, candidate_version="0.4.0"):
    return _RELEASE.candidate_pair(directory, kind, candidate_version=candidate_version)


def native_pair(kind, pair, candidate_version="0.4.0"):
    return _RELEASE.native_pair(kind, pair, candidate_version=candidate_version)


def plan(args, targets):
    return _RELEASE.plan(args, targets, script_label="scripts/rehearse-v04.py",
                         default_candidate="0.4.0", default_baseline="0.3.0",
                         include_versions_in_plan=False)


def run_guest(args, release, old, current):
    return _RELEASE.run_guest(args, release, old, current, run_prefix="isg-v04")


def main(argv=None):
    return _RELEASE.main(
        argv=argv,
        default_candidate="0.4.0",
        default_baseline="0.3.0",
        script_label="scripts/rehearse-v04.py",
        lock_path="/run/isg-v04-rehearsal.lock",
        run_prefix="isg-v04",
        include_versions_in_plan=False,
        description=__doc__,
    )


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as exc:
        sys.exit("v0.4 rehearsal: {}".format(exc))
