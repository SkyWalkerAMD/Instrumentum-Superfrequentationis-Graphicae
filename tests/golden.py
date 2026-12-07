"""Run the owning Rust implementations, then match positive per-vector evidence by ID."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from support import HERE, equal


TARGETS = [
    ("vf", 31, ["-p", "isg-vf-engine", "--test", "golden", "published_vf_vectors"]),
    ("fan", 14, ["-p", "isg-fan-engine", "--lib", "replay_all_fan_vectors"]),
    ("safeguard", 12, ["-p", "isg-safeguard-engine", "--lib", "golden::"]),
    ("apply", 14, ["-p", "isg-nvml-hal", "--test", "apply_vectors"]),
    ("profile", 18, ["-p", "isg-config", "--test", "profile_vectors", "profile_golden_vectors"]),
]


def check(source, name, count, target):
    vector_file = source / "docs/discovery/deep/vectors" / (name + ".json")
    cases = json.loads(vector_file.read_text(encoding="utf-8"))["cases"]
    ids = [c["id"] for c in cases]
    equal([len(ids), len(set(ids))], [count, count], "published " + name + " IDs")
    argv = ["cargo", "test", "--locked", "--offline"] + target + ["--", "--nocapture", "--test-threads=1"]
    run = subprocess.run(argv, cwd=str(source), env=dict(os.environ, CARGO_TERM_COLOR="never"),
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8")
    if run.returncode:
        print(run.stdout, file=sys.stderr)
        raise RuntimeError("{} returned {}".format(argv, run.returncode))
    for case in ids:
        token = re.escape(case)
        if name in ("safeguard", "apply"):
            test = case if name == "safeguard" else case[len("apply-"):]
            pattern = r"^test (?:[^ ]+::)*" + re.escape(test.replace("-", "_")) + r" \.\.\. ok$"
        elif name == "profile":
            pattern = r"(?<![\w-])" + token + r" passed$"
        else:
            pattern = r"\bpassed " + token + r"$"
        if len(re.findall(pattern, run.stdout, re.MULTILINE)) != 1:
            print(run.stdout, file=sys.stderr)
            raise AssertionError("expected exactly one positive Rust result for " + case)
    return ids


def main():
    root = Path(sys.argv[1]).resolve()
    chapter = (root / "docs/discovery/deep/14-virtual-hardware-simulator-spec.md").read_text(encoding="utf-8")
    block = re.search(r"^`{3}json\s*\n(.*?)\n`{3}", chapter, re.MULTILINE | re.DOTALL)
    equal(json.loads((HERE / "scenarios.json").read_text(encoding="utf-8")),
          json.loads(block.group(1)), "published Chapter 14 cases")
    start = time.monotonic()
    good, failed = [], []
    for name, count, args in TARGETS:
        try:
            ids = check(root, name, count, args)
            good.extend(ids)
            print(json.dumps(dict(suite="golden", group=name, passed=count, vector_ids=ids)), flush=True)
        except Exception as e:
            print(str(e), file=sys.stderr)
            failed.append(name)
    total = sum(t[1] for t in TARGETS)
    equal(len(good), len(set(good)), "globally unique passed IDs")
    print(json.dumps(dict(suite="golden", passed=len(good), failed=total-len(good), total=total,
                          failed_groups=failed, seconds=round(time.monotonic() - start, 3))))
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
