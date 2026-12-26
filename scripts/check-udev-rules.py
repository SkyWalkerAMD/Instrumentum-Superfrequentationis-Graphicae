#!/usr/bin/env python3
"""Static syntax, match-matrix, and security checker for packaging/udev/70-isg.rules."""

import argparse
import fnmatch
import re
import sys
from pathlib import Path


TOKEN_RE = re.compile(
    r"""^\s*([A-Z_]+)(?:\{([^}]+)\})?\s*(==|!=|\+=|-=|:=|=)\s*"([^"]*)"\s*(?:,(.*))?$"""
)

REQUIRED_PCI_HITS = (
    ("0x10de", "0x030000"),
    ("0x10de", "0x030200"),
    ("0x10de", "0x038000"),
    ("0x10de", "0x120000"),
    ("0x1002", "0x030000"),
    ("0x1002", "0x030200"),
    ("0x1002", "0x038000"),
    ("0x1002", "0x120000"),
)

REQUIRED_PCI_MISSES = (
    ("0x8086", "0x030000"),
    ("0x8086", "0x038000"),
    ("0x8086", "0x120000"),
    ("0x10de", "0x040300"),
    ("0x1002", "0x040300"),
    ("0x10de", "0x0c0330"),
    ("0x1002", "0x0c0330"),
    ("0x10de", "0x0c8000"),
    ("0x1002", "0x060400"),
)

FORBIDDEN_PCI_KEYS = frozenset((
    "MODE",
    "OWNER",
    "GROUP",
    "TAG",
    "RUN",
    "SECLABEL",
))

FORBIDDEN_HID_KEYS = frozenset((
    "RUN",
    "GROUP",
))

EXPECTED_HID_SECLABEL = "system_u:object_r:isg_plugin_hid_device_t:s0"
EXPECTED_HID_POLICY_TEST = "/usr/share/selinux/packages/isg.pp"


def read_rule_lines(path):
    """Read logical udev rule lines, skipping comments and joining continuations."""
    raw_lines = path.read_text(encoding="utf-8").splitlines()
    logical = []
    buf = ""
    start_line = None
    for lineno, raw in enumerate(raw_lines, 1):
        stripped = raw.strip()
        if not buf:
            if not stripped or stripped.startswith("#"):
                continue
            start_line = lineno
        if raw.endswith("\\"):
            buf += raw[:-1]
        else:
            buf += raw
            logical.append((start_line, buf.strip()))
            buf = ""
            start_line = None
    if buf:
        logical.append((start_line, buf.strip()))
    return logical


def parse_rule(lineno, line):
    """Parse a single udev rule line into a list of (key, param, op, value) tuples."""
    tokens = []
    rest = line
    while rest.strip():
        match = TOKEN_RE.match(rest)
        if not match:
            raise ValueError("line {}: invalid udev rule syntax near {!r}".format(lineno, rest))
        key, param, op, value, trailing = match.groups()
        tokens.append((key, param, op, value))
        if trailing is None:
            break
        rest = trailing
        if not rest.strip():
            raise ValueError("line {}: trailing comma in udev rule".format(lineno))
    if not tokens:
        raise ValueError("line {}: empty udev rule".format(lineno))
    return tokens


def udev_pattern_matches(pattern, actual):
    if actual is None:
        return False
    return any(fnmatch.fnmatchcase(actual, alt) for alt in pattern.split("|"))


def eval_rules(rules, subsystem, attrs=None, env=None, tests=None):
    """Evaluate parsed udev rules against a synthetic device event."""
    attrs = dict(attrs or {})
    state_env = dict(env or {})
    tests = set(tests or ())
    applied = {
        "env": state_env,
        "tags_add": set(),
        "tags_remove": set(),
        "owner": None,
        "group": None,
        "mode": None,
        "seclabel": {},
    }

    for _, tokens in rules:
        matched = True
        for key, param, op, value in tokens:
            if op not in ("==", "!="):
                continue
            if key == "SUBSYSTEM" and param is None:
                actual = subsystem
                hit = udev_pattern_matches(value, actual)
            elif key == "ATTR" and param is not None:
                hit = udev_pattern_matches(value, attrs.get(param))
            elif key == "ENV" and param is not None:
                hit = udev_pattern_matches(value, state_env.get(param))
            elif key == "TEST" and param is None:
                hit = value in tests
            else:
                # Unknown match condition cannot be assumed to match.
                hit = False
            if op == "!=":
                hit = not hit
            if not hit:
                matched = False
                break
        if not matched:
            continue

        for key, param, op, value in tokens:
            if op in ("==", "!="):
                continue
            if key == "ENV" and param is not None:
                if op in ("=", ":="):
                    state_env[param] = value
                elif op == "+=":
                    state_env[param] = state_env.get(param, "") + value
            elif key == "TAG" and param is None:
                if op in ("+=", "=", ":="):
                    applied["tags_add"].add(value)
                elif op == "-=":
                    applied["tags_remove"].add(value)
            elif key == "OWNER" and param is None:
                applied["owner"] = value
            elif key == "GROUP" and param is None:
                applied["group"] = value
            elif key == "MODE" and param is None:
                applied["mode"] = value
            elif key == "SECLABEL" and param is not None:
                applied["seclabel"][param] = value

    return applied


def check_udev_rules(path):
    if not path.is_file():
        raise ValueError("missing udev rules file: {}".format(path))

    parsed = []
    for lineno, line in read_rule_lines(path):
        parsed.append((lineno, parse_rule(lineno, line)))
    if not parsed:
        raise ValueError("{}: contains no udev rules".format(path))

    errors = []
    pci_rule_count = 0
    hid_rule_count = 0

    for lineno, tokens in parsed:
        subsystems = [
            value for key, param, op, value in tokens
            if key == "SUBSYSTEM" and param is None and op == "=="
        ]
        assigns_gpu_candidate = any(
            key == "ENV" and param == "ISG_GPU_CANDIDATE" and op not in ("==", "!=")
            for key, param, op, _ in tokens
        )
        is_pci = "pci" in subsystems or assigns_gpu_candidate
        is_hid = "hidraw" in subsystems

        if is_pci:
            pci_rule_count += 1
            for key, param, op, value in tokens:
                if op in ("==", "!="):
                    continue
                if key in FORBIDDEN_PCI_KEYS:
                    errors.append(
                        "line {}: forbidden PCI assignment {}{}{!r}".format(lineno, key, op, value))
                elif key == "ENV" and param == "ISG_GPU_CANDIDATE":
                    if op not in ("=", ":=") or value != "1":
                        errors.append(
                            "line {}: unexpected ISG_GPU_CANDIDATE assignment {!r}{!r}".format(
                                lineno, op, value))
                else:
                    errors.append(
                        "line {}: unexpected PCI assignment {}({}) {}".format(
                            lineno, key, param, op))
        elif is_hid:
            hid_rule_count += 1
            for key, param, op, value in tokens:
                if op in ("==", "!="):
                    continue
                if key in FORBIDDEN_HID_KEYS:
                    errors.append(
                        "line {}: forbidden hidraw assignment {}{}{!r}".format(lineno, key, op, value))
                if key == "TAG" and op in ("+=", "=", ":=") and value == "uaccess":
                    errors.append("line {}: hidraw rule must not grant TAG+=\"uaccess\"".format(lineno))
                if key == "MODE" and value != "0440":
                    errors.append("line {}: hidraw MODE must remain '0440' (got {!r})".format(lineno, value))
        else:
            errors.append("line {}: unexpected non-pci/non-hidraw udev rule (subsystems={!r})".format(
                lineno, subsystems))

    if pci_rule_count == 0:
        errors.append("missing PCI GPU inventory rules")
    if hid_rule_count < 2:
        errors.append("expected passive HID permission and SELinux label rules")

    for vendor, pci_class in REQUIRED_PCI_HITS:
        res = eval_rules(parsed, "pci", attrs={"vendor": vendor, "class": pci_class})
        if res["env"].get("ISG_GPU_CANDIDATE") != "1":
            errors.append("PCI GPU ({}, {}) did not match ISG_GPU_CANDIDATE=1".format(vendor, pci_class))

    for vendor, pci_class in REQUIRED_PCI_MISSES:
        res = eval_rules(parsed, "pci", attrs={"vendor": vendor, "class": pci_class})
        if "ISG_GPU_CANDIDATE" in res["env"]:
            errors.append("non-GPU PCI device ({}, {}) unexpectedly matched ISG_GPU_CANDIDATE".format(
                vendor, pci_class))

    # Passive HID rules must only trigger when ISG_PASSIVE_HID=="1".
    hid_plain = eval_rules(parsed, "hidraw", env={}, tests={EXPECTED_HID_POLICY_TEST})
    if (hid_plain["owner"] is not None or hid_plain["mode"] is not None
            or hid_plain["tags_remove"] or hid_plain["seclabel"]):
        errors.append("passive HID rules matched a hidraw device without ISG_PASSIVE_HID=1")

    hid_no_policy = eval_rules(parsed, "hidraw", env={"ISG_PASSIVE_HID": "1"}, tests=set())
    if (hid_no_policy["owner"] != "root"
            or hid_no_policy["mode"] != "0440"
            or "uaccess" not in hid_no_policy["tags_remove"]
            or "uaccess" in hid_no_policy["tags_add"]):
        errors.append("passive HID ownership/mode/uaccess rule is missing or altered")
    if hid_no_policy["seclabel"]:
        errors.append("passive HID SELinux label rule must be gated on TEST==isg.pp")

    hid_with_policy = eval_rules(
        parsed, "hidraw", env={"ISG_PASSIVE_HID": "1"}, tests={EXPECTED_HID_POLICY_TEST}
    )
    if hid_with_policy["seclabel"].get("selinux") != EXPECTED_HID_SECLABEL:
        errors.append("passive HID SELinux label rule missing expected {!r} (got {!r})".format(
            EXPECTED_HID_SECLABEL, hid_with_policy["seclabel"].get("selinux")))

    if errors:
        raise ValueError("{}: {}".format(path.name, "; ".join(errors)))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "rules_file",
        type=Path,
        help="path to 70-isg.rules udev rules file",
    )
    args = parser.parse_args(argv)

    try:
        check_udev_rules(args.rules_file)
    except (OSError, ValueError) as exc:
        sys.exit("udev rules: {}".format(exc))
    print("udev rules check passed ({})".format(args.rules_file.name))


if __name__ == "__main__":
    main()
