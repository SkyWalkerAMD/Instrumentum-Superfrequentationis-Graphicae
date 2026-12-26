"""Exercise the Rocky 8 exception and strict raw-zero windows without a policy reload."""

import contextlib
import importlib.util
import io
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path


SCRIPT_PATH = Path(__file__).with_name("test-package-audit.py")
spec = importlib.util.spec_from_file_location("package_audit", str(SCRIPT_PATH))
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)
tag = "isg-package-10-100"
identity = dict(pid=77, uid=81, context="system_u:system_r:system_dbusd_t:s0")


def record(kind, serial, body):
    return "type={} msg=audit(1000.{:03d}:{}): {}\n".format(kind, serial, serial, body)


def mark(serial, name):
    return record("USER", serial, "pid=8 uid=0 auid=1000 ses=6 msg='text={} exe=\"/usr/sbin/auditctl\" "
                  "hostname=? addr=? terminal=? res=success'".format(name))


def receipt(plan=audit.FRESH, start_generation=4, decisions=False, cold=False,
            candidate_version=None, baseline_version=None):
    data = mark(1, tag+"-begin")
    for i, op in enumerate(plan):
        first, seq = 2 + i*10, start_generation+i+1
        page = 0 if cold and i == 0 else seq-1
        pre = "{}-avd-{}".format(page, seq-1) if decisions else str(page)
        post = "{}-avd-{}".format(seq, seq) if decisions else str(seq)
        data += mark(first, "{}-tx-{}-begin-{}".format(tag, op, pre))
        data += record("MAC_POLICY_LOAD", first+1, "auid=1000 ses=6 lsm=selinux res=1")
        data += record("SYSCALL", first+1, 'arch=c000003e syscall=1 success=yes exit=123 uid=0 euid=0 '
                       'auid=1000 ses=6 comm="load_policy" exe="/usr/sbin/load_policy"')
        if op in audit.RPM_TRANSACTIONS:
            action = audit.RPM_TRANSACTIONS[op]
            version = audit.transaction_version(op, plan, candidate_version=candidate_version,
                                                baseline_version=baseline_version)
            data += record("SOFTWARE_UPDATE", first+2, "pid=8 uid=0 auid=1000 ses=6 msg='op={} "
                           "sw=\"isg-{}-1.el8.x86_64\" sw_type=rpm root_dir=\"/\" comm=\"dnf\" res=success'".format(action, version))
        data += mark(first+3, "{}-tx-{}-commit-{}".format(tag, op, post))
        # Real D-Bus delivery may follow the successful package command.
        data += record("USER_AVC", first+4, "pid=77 uid=81 auid=4294967295 ses=4294967295 subj={} "
                       "msg='avc:  received policyload notice (seqno={})  exe=\"/usr/bin/dbus-daemon\" "
                       "sauid=81 hostname=? addr=? terminal=?'".format(identity["context"], seq))
    return data + mark(5 + 10*len(plan), tag+"-end")


def check(data, legacy=True, steady=False, lost=0, lost_start=0,
          candidate_version=None, baseline_version=None):
    with contextlib.redirect_stdout(io.StringIO()):
        return audit.check(io.StringIO(data), tag+"-begin", tag+"-end", identity if legacy else None,
                           steady, lost_start=lost_start, lost_end=lost,
                           candidate_version=candidate_version, baseline_version=baseline_version)


def reject(data, **args):
    try:
        check(data, **args)
    except ValueError:
        return
    raise AssertionError("unexpectedly accepted " + repr(args))


def expect_value_error(fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except ValueError:
        return
    raise AssertionError("expected ValueError for {}({!r}, {!r})".format(fn.__name__, args, kwargs))


def cargo_workspace_version(repo_root):
    text = (Path(repo_root) / "Cargo.toml").read_text(encoding="utf-8")
    section = re.search(r"(?m)^\[workspace\.package\]\s*$(.*?)(?:^\[|\Z)", text, re.S)
    assert section is not None, "missing [workspace.package] in Cargo.toml"
    match = re.search(r'(?m)^\s*version\s*=\s*"([^"]+)"', section.group(1))
    assert match is not None, "missing version in [workspace.package]"
    return match.group(1)


def workspace_version_and_validation():
    repo_root = SCRIPT_PATH.resolve().parents[1]
    expected = cargo_workspace_version(repo_root)
    assert audit.workspace_version() == expected
    assert audit.workspace_version(repo_root) == expected
    assert audit.workspace_version(str(repo_root)) == expected
    for valid in ("0.2.0", "0.3.0", "0.4.0", "0.5.0", "1.2.3", "0.5.0~rc1", "0.5.0+1", "0.5.0.1"):
        assert audit.validate_version(valid) == valid
    for invalid in ("", "0", "v0.5.0", "0.5.0-1", "0.5.0.*", "0.5.0+", "0.5.0~", "0.5.0.",
                    "0.5.0..", "../0.5.0", "0.5.0/..", "0.5.0\n", " 0.5.0", "0.5.0 ",
                    "0.5.0|0.4.0", "(0.5.0)", "0.5.0;id", None, 5, True):
        expect_value_error(audit.validate_version, invalid)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "Cargo.toml").write_text(
            '[package]\nversion = "9.9.9"\n\n'
            '[workspace.package] # header comment\n'
            '# version = "0.1.0"\n'
            'version = "0.5.0" # inline comment\n'
            'edition = "2021"\n\n'
            '[workspace.dependencies]\n'
            'version = "8.8.8"\n',
            encoding="utf-8",
        )
        assert audit.workspace_version(root) == "0.5.0"
        (root / "Cargo.toml").write_text("[workspace.package]\nversion = '0.4.0'\n", encoding="utf-8")
        assert audit.workspace_version(root) == "0.4.0"
        for bad_toml in (
            '[workspace]\nmembers = []\n',
            '[workspace.package]\nedition = "2021"\n',
            '[workspace.package]\nversion = "0.4.0"\nversion = "0.5.0"\n',
            '[workspace.package]\nversion = "0.5.0.*"\n',
            '[workspace.package]\nversion = "../0.5.0"\n',
        ):
            (root / "Cargo.toml").write_text(bad_toml, encoding="utf-8")
            expect_value_error(audit.workspace_version, root)


def parameterized_lifecycles():
    # Positive matrix across FRESH, UPGRADE, and UPGRADE_V02 for 0.4.0 and 0.5.0.
    for cand in ("0.4.0", "0.5.0"):
        fresh_raw = receipt(audit.FRESH, candidate_version=cand)
        assert 'sw="isg-{}-1.el8.x86_64"'.format(cand) in fresh_raw
        seen = check(fresh_raw, candidate_version=cand)
        assert [n["transaction"] for n in seen["policyload_notices"]] == list(audit.FRESH)
        other = "0.5.0" if cand == "0.4.0" else "0.4.0"
        reject(fresh_raw, candidate_version=other)
        for bad_base in ("0.2.0", "0.3.0", "0.4.0"):
            reject(fresh_raw, candidate_version=cand, baseline_version=bad_base)
            expect_value_error(audit.transaction_version, "candidate-install", audit.FRESH, cand, bad_base)
        expect_value_error(audit.transaction_version, "baseline-install", audit.FRESH, cand, None)

        for base in (None, "0.2.0"):
            v02_raw = receipt(audit.UPGRADE_V02, candidate_version=cand, baseline_version=base)
            assert 'sw="isg-0.2.0-1.el8.x86_64"' in v02_raw
            assert 'sw="isg-{}-1.el8.x86_64"'.format(cand) in v02_raw
            seen_v02 = check(v02_raw, candidate_version=cand, baseline_version=base)
            assert [n["transaction"] for n in seen_v02["policyload_notices"]] == list(audit.UPGRADE_V02)
            reject(v02_raw, candidate_version=other, baseline_version=base)
            for wrong_v02_base in ("0.3.0", "0.4.0"):
                reject(v02_raw, candidate_version=cand, baseline_version=wrong_v02_base)
                expect_value_error(audit.transaction_version, "baseline-install", audit.UPGRADE_V02, cand, wrong_v02_base)

    upgrade_cases = (
        ("0.4.0", None, "0.3.0"),
        ("0.4.0", "0.3.0", "0.3.0"),
        ("0.5.0", None, "0.3.0"),
        ("0.5.0", "0.3.0", "0.3.0"),
        ("0.5.0", "0.4.0", "0.4.0"),
    )
    for cand, base_arg, expected_base in upgrade_cases:
        raw_up = receipt(audit.UPGRADE, candidate_version=cand, baseline_version=base_arg)
        assert 'sw="isg-{}-1.el8.x86_64"'.format(expected_base) in raw_up
        assert 'sw="isg-{}-1.el8.x86_64"'.format(cand) in raw_up
        seen_up = check(raw_up, candidate_version=cand, baseline_version=base_arg)
        assert [n["transaction"] for n in seen_up["policyload_notices"]] == list(audit.UPGRADE)
        other_cand = "0.5.0" if cand == "0.4.0" else "0.4.0"
        reject(raw_up, candidate_version=other_cand, baseline_version=base_arg)
        reject(raw_up, candidate_version=cand, baseline_version="0.2.0")
        expect_value_error(audit.transaction_version, "baseline-install", audit.UPGRADE, cand, "0.2.0")

    # Cross-baseline rejection: 0.3.0 -> 0.5.0 vs 0.4.0 -> 0.5.0.
    up_03_05 = receipt(audit.UPGRADE, candidate_version="0.5.0", baseline_version="0.3.0")
    up_04_05 = receipt(audit.UPGRADE, candidate_version="0.5.0", baseline_version="0.4.0")
    reject(up_03_05, candidate_version="0.5.0", baseline_version="0.4.0")
    reject(up_04_05, candidate_version="0.5.0", baseline_version="0.3.0")
    reject(up_04_05, candidate_version="0.5.0")  # default UPGRADE baseline is 0.3.0, not 0.4.0
    # Single-transaction mutations inside 0.4.0 -> 0.5.0 must fail closed.
    reject(up_04_05.replace('sw="isg-0.5.0-', 'sw="isg-0.4.0-', 1),
           candidate_version="0.5.0", baseline_version="0.4.0")
    reject(up_04_05.replace('sw="isg-0.4.0-', 'sw="isg-0.3.0-', 1),
           candidate_version="0.5.0", baseline_version="0.4.0")

    # Candidate == baseline rejections.
    for same in ("0.3.0", "0.4.0", "0.5.0"):
        expect_value_error(audit.transaction_version, "candidate-upgrade", audit.UPGRADE, same, same)
        reject(up_04_05, candidate_version=same, baseline_version=same)
    expect_value_error(audit.transaction_version, "candidate-upgrade", audit.UPGRADE, "0.3.0", None)
    expect_value_error(audit.transaction_version, "candidate-upgrade", audit.UPGRADE_V02, "0.2.0", None)
    expect_value_error(audit.transaction_version, "compat-before-baseline", audit.UPGRADE_V02, "0.5.0", "0.2.0")

    # Malformed / regex-metachar version strings must fail closed everywhere.
    strict = mark(1, tag+"-begin") + mark(25, tag+"-end")
    for malformed in ("", "0.5.0.*", "../0.5.0", "0.5.0|0.4.0", "0.5.0\n", "v0.5.0"):
        expect_value_error(audit.transaction_version, "candidate-install", audit.FRESH, malformed, None)
        expect_value_error(audit.transaction_version, "baseline-install", audit.UPGRADE, "0.5.0", malformed)
        reject(up_04_05, candidate_version=malformed, baseline_version="0.4.0")
        reject(up_04_05, candidate_version="0.5.0", baseline_version=malformed)
        reject(strict, legacy=False, steady=True, candidate_version=malformed)
    reject(strict, legacy=False, steady=True, candidate_version="0.5.0", baseline_version="0.4.0")


def policy_state_and_runtime_persistence():
    ws_ver = audit.workspace_version()
    other_ws = "0.5.0" if ws_ver != "0.5.0" else "0.4.0"
    state = {"enforce": "Enforcing", "rpm_version": "0.4.0", "controller_pid": 100, "provider_pid": 200,
             "clock": 100.0, "markers": []}

    def fake_command(*args):
        if args == ("getenforce",):
            return state["enforce"]
        if args == ("rpm", "-q", "--qf", "%{VERSION}", "isg"):
            return state["rpm_version"]
        if args == ("semodule", "-s", "targeted", "-lfull"):
            return "200 isg cil\n100 base pp\n"
        raise AssertionError("unexpected command: {!r}".format(args))

    def fake_check_call(cmd, cwd=None):
        assert cmd == ["semodule", "-s", "targeted", "-X", "200", "-H", "-E", "isg"]
        (Path(cwd) / "isg.pp").write_bytes(b"policy")

    def fake_digest(path):
        name = Path(str(path)).name
        if name == "isg.pp":
            return "a" * 64
        if name == "policy":
            return "b" * 64
        raise AssertionError("unexpected digest target: {!r}".format(path))

    def fake_marker(t, directory, edge):
        state["markers"].append((t, str(directory), edge))

    def fake_main_pid(unit, executable):
        if unit == "isgd.service" and executable == "/usr/sbin/isgd":
            return state["controller_pid"]
        if unit == "isg-plugin-labpsu.service" and executable == "/usr/libexec/isg/plugins/isgctl":
            return state["provider_pid"]
        raise AssertionError("unexpected main_pid: {!r} {!r}".format(unit, executable))

    def fake_sample_cli():
        return dict(whoami=dict(sim_mode=True), device_count=1, plugin=dict(provider="labpsu", online=True))

    def fake_monotonic():
        return state["clock"]

    def fake_sleep(seconds):
        state["clock"] += seconds

    saved = (audit.command, audit.digest, audit.audit_lost, audit.policy_sequence, audit.boot_id,
             audit.subprocess.check_call, audit.runtime_marker, audit.main_pid, audit.sample_cli,
             audit.time.monotonic, audit.time.sleep)
    audit.command = fake_command
    audit.digest = fake_digest
    audit.audit_lost = lambda: 0
    audit.policy_sequence = lambda: 7
    audit.boot_id = lambda: "00000000-0000-0000-0000-000000000001"
    audit.subprocess.check_call = fake_check_call
    audit.runtime_marker = fake_marker
    audit.main_pid = fake_main_pid
    audit.sample_cli = fake_sample_cli
    audit.time.monotonic = fake_monotonic
    audit.time.sleep = fake_sleep
    try:
        with tempfile.TemporaryDirectory() as tmp:
            # Direct policy_state verification for 0.4.0, 0.5.0, and default workspace_version().
            state["rpm_version"] = "0.4.0"
            ps_04 = audit.policy_state(tmp, candidate_version="0.4.0")
            assert ps_04["rpm_module_sha256"] == "a" * 64 and ps_04["policyload_sequence"] == 7
            expect_value_error(audit.policy_state, tmp, "0.5.0")

            state["rpm_version"] = "0.5.0"
            ps_05 = audit.policy_state(tmp, candidate_version="0.5.0")
            assert ps_05 == ps_04
            expect_value_error(audit.policy_state, tmp, "0.4.0")

            state["rpm_version"] = ws_ver
            assert audit.policy_state(tmp) == ps_04
            state["rpm_version"] = other_ws
            expect_value_error(audit.policy_state, tmp)

            state["rpm_version"] = "0.5.0"
            expect_value_error(audit.policy_state, tmp, "0.5.0.*")
            state["enforce"] = "Permissive"
            expect_value_error(audit.policy_state, tmp, "0.5.0")
            state["enforce"] = "Enforcing"

            # Runtime persistence: --start-runtime persists candidate_version;
            # --sample-runtime and --end-runtime enforce it consistently.
            rt_dir = Path(tmp) / "rt-050"
            rt_dir.mkdir()
            state["rpm_version"] = "0.5.0"
            state["controller_pid"] = 100
            audit.runtime("--start-runtime", tag, rt_dir, [], candidate_version="0.5.0")
            saved_state = json.loads((rt_dir / "runtime-before-restart.json").read_text(encoding="utf-8"))
            assert saved_state["candidate_version"] == "0.5.0"
            assert state["markers"][-1][2] == "restart-begin"

            # Simulate restart to new controller PID; verify --sample-runtime without CLI flag reads 0.5.0.
            state["controller_pid"] = 101
            state["rpm_version"] = "0.4.0"
            expect_value_error(audit.runtime, "--sample-runtime", tag, rt_dir, ["101", "200"])
            state["rpm_version"] = "0.5.0"
            expect_value_error(audit.runtime, "--sample-runtime", tag, rt_dir, ["101", "200"], "0.4.0")
            with contextlib.redirect_stdout(io.StringIO()):
                audit.runtime("--sample-runtime", tag, rt_dir, ["101", "200"])
            assert (rt_dir / "runtime-sample.json").is_file()

            # Verify --end-runtime fails closed on drifted RPM version OR mismatched CLI version,
            # while still emitting restart-end marker.
            state["rpm_version"] = "0.4.0"
            expect_value_error(audit.runtime, "--end-runtime", tag, rt_dir, [])
            assert state["markers"][-1][2] == "restart-end"

            state["rpm_version"] = "0.5.0"
            expect_value_error(audit.runtime, "--end-runtime", tag, rt_dir, [], "0.4.0")
            assert state["markers"][-1][2] == "restart-end"

            audit.runtime("--end-runtime", tag, rt_dir, [])
            audit.runtime("--end-runtime", tag, rt_dir, [], candidate_version="0.5.0")

            # Also verify default --start-runtime uses workspace_version().
            rt_default = Path(tmp) / "rt-default"
            rt_default.mkdir()
            state["rpm_version"] = ws_ver
            audit.runtime("--start-runtime", tag, rt_default, [])
            default_state = json.loads((rt_default / "runtime-before-restart.json").read_text(encoding="utf-8"))
            assert default_state["candidate_version"] == ws_ver
    finally:
        (audit.command, audit.digest, audit.audit_lost, audit.policy_sequence, audit.boot_id,
         audit.subprocess.check_call, audit.runtime_marker, audit.main_pid, audit.sample_cli,
         audit.time.monotonic, audit.time.sleep) = saved


def cli_and_runtime_parser_checks():
    assert audit.parse_runtime_cli(["--start-runtime", tag, "/tmp/d"]) == ("--start-runtime", tag, "/tmp/d", [], None)
    assert audit.parse_runtime_cli(["--start-runtime", tag, "/tmp/d", "core.rpm", "/tmp/bin"]) == (
        "--start-runtime", tag, "/tmp/d", ["core.rpm", "/tmp/bin"], None)
    assert audit.parse_runtime_cli(
        ["--start-runtime", "--candidate-version", "0.5.0", tag, "/tmp/d", "core.rpm", "/tmp/bin"]
    ) == ("--start-runtime", tag, "/tmp/d", ["core.rpm", "/tmp/bin"], "0.5.0")
    assert audit.parse_runtime_cli(
        ["--start-runtime", tag, "/tmp/d", "core.rpm", "/tmp/bin", "--candidate-version", "0.5.0"]
    ) == ("--start-runtime", tag, "/tmp/d", ["core.rpm", "/tmp/bin"], "0.5.0")
    assert audit.parse_runtime_cli(
        ["--candidate-version=0.5.0", "--start-runtime", tag, "/tmp/d"]
    ) == ("--start-runtime", tag, "/tmp/d", [], "0.5.0")
    assert audit.parse_runtime_cli(
        ["--sample-runtime", tag, "/tmp/d", "101", "200"]
    ) == ("--sample-runtime", tag, "/tmp/d", ["101", "200"], None)
    assert audit.parse_runtime_cli(
        ["--end-runtime", tag, "/tmp/d", "--candidate-version=0.5.0"]
    ) == ("--end-runtime", tag, "/tmp/d", [], "0.5.0")
    assert audit.is_runtime_invocation(["--candidate-version", "0.5.0", "--start-runtime", tag, "/tmp/d"])
    assert not audit.is_runtime_invocation(["--candidate-version", "0.5.0", tag + "-begin", tag + "-end"])
    for bad_argv in (
        ["--start-runtime", tag],
        ["--start-runtime", tag, "/tmp/d", "only-one-extra"],
        ["--start-runtime", "--candidate-version"],
        ["--start-runtime", "--candidate-version", "0.4.0", "--candidate-version", "0.5.0", tag, "/tmp/d"],
        ["--start-runtime", "--unknown", tag, "/tmp/d"],
        ["--start-runtime", "--end-runtime", tag, "/tmp/d"],
    ):
        expect_value_error(audit.parse_runtime_cli, bad_argv)

    strict = mark(1, tag + "-begin") + mark(25, tag + "-end")
    base_cmd = [sys.executable, "-B", str(SCRIPT_PATH), tag + "-begin", tag + "-end",
                "--lost-start", "0", "--lost-end", "0"]
    for extra in (
        ["--candidate-version", "0.5.0", "--baseline-version", "0.4.0"],
        ["--steady", "--candidate-version", "0.5.0"],
    ):
        proc = subprocess.run(base_cmd + extra, input=strict,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              universal_newlines=True, timeout=30)
        assert proc.returncode == 0, "CLI rejected valid args {!r}: {}".format(extra, proc.stderr)
    for bad_extra in (
        ["--candidate-version", "0.5.0.*"],
        ["--candidate-version", "0.5.0", "--baseline-version", "0.5.0"],
        ["--candidate-version", "0.5.0", "--baseline-version", "../0.4.0"],
        ["--steady", "--baseline-version", "0.4.0"],
    ):
        proc = subprocess.run(base_cmd + bad_extra, input=strict,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              universal_newlines=True, timeout=30)
        assert proc.returncode != 0, "CLI accepted invalid args {!r}".format(bad_extra)

    # Exercise main() with --rocky8-dbus, --candidate-version, and --baseline-version.
    up_04_05 = receipt(audit.UPGRADE, candidate_version="0.5.0", baseline_version="0.4.0")
    up_03_05 = receipt(audit.UPGRADE, candidate_version="0.5.0", baseline_version="0.3.0")
    saved_dbus, saved_argv, saved_stdin = audit.dbus_identity, sys.argv, sys.stdin
    try:
        with tempfile.TemporaryDirectory() as tmp:
            dbus_file = Path(tmp) / "rocky8-dbus-identity.json"
            dbus_file.write_text(json.dumps(identity), encoding="utf-8")
            audit.dbus_identity = lambda: dict(identity)
            sys.argv = [str(SCRIPT_PATH), tag + "-begin", tag + "-end",
                        "--rocky8-dbus", str(dbus_file), "--lost-start", "0", "--lost-end", "0",
                        "--candidate-version", "0.5.0", "--baseline-version", "0.4.0"]
            sys.stdin = io.StringIO(up_04_05)
            with contextlib.redirect_stdout(io.StringIO()):
                audit.main()
            sys.stdin = io.StringIO(up_03_05)
            with contextlib.redirect_stdout(io.StringIO()):
                expect_value_error(audit.main)
    finally:
        audit.dbus_identity, sys.argv, sys.stdin = saved_dbus, saved_argv, saved_stdin


def cold_boot_and_missing_notices():
    raw = receipt(audit.UPGRADE, start_generation=1, decisions=True, cold=True)
    seen = check(raw)
    assert seen["kernel_load_count"] == seen["matched_notice_count"] == len(audit.UPGRADE)
    assert seen["missing_notice_seqnos"] == []
    first = seen["policy_transactions"][0]
    assert (first["status_page_before"], first["decision_before"], first["status_page_after"],
            first["decision_after"], first["expected_notice_seqno"]) == (0, 1, 2, 2, 2)
    assert check(receipt(decisions=True))["kernel_load_count"] == 2
    for old, new in (("begin-0-avd-1", "begin-0"), ("begin-0-avd-1", "begin-0-avd-0"),
                     ("begin-0-avd-1", "begin-0-avd-2"), ("begin-0-avd-1", "begin-2-avd-1"),
                     ("commit-2-avd-2", "commit-3-avd-3"), ("commit-2-avd-2", "commit-1-avd-2"),
                     ("begin-2-avd-2", "begin-0-avd-2"), ("begin-2-avd-2", "begin-4-avd-4")):
        assert old in raw
        reject(raw.replace(old, new, 1))
    reject(receipt(start_generation=1, cold=True))
    middle = seen["policyload_notices"][4]
    # A missing or duplicated delivery and a second real kernel load fail independently.
    reject(raw.replace(middle["raw"], middle["raw"] + "\n" + middle["raw"]))
    reject(raw.replace(middle["load_raw"], middle["load_raw"] + "\n" + middle["load_raw"]))
    reject(raw.replace(middle["syscall_raw"] + "\n", ""))
    missing = raw.replace(middle["raw"] + "\n", "")
    output = io.StringIO()
    with contextlib.redirect_stdout(output):
        try:
            audit.check(io.StringIO(missing), tag+"-begin", tag+"-end", identity, lost_start=0, lost_end=0)
        except ValueError:
            pass
        else:
            raise AssertionError("accepted a missing native notice in the middle of the package lifecycle")
    failed = json.loads(output.getvalue().splitlines()[-1])
    assert failed["kernel_load_count"] == len(audit.UPGRADE)
    assert failed["matched_notice_count"] == failed["raw_user_avc"] == len(audit.UPGRADE) - 1
    assert failed["missing_notice_seqnos"] == [middle["seqno"]] and failed["policy_transactions"][4]["notice_serial"] is None


def main():
    raw = receipt()
    accepted = check(raw)
    assert accepted["raw_user_avc"] == 2 and [n["seqno"] for n in accepted["policyload_notices"]] == [5, 6]
    upgrade = receipt(audit.UPGRADE)
    assert [n["transaction"] for n in check(upgrade)["policyload_notices"]] == list(audit.UPGRADE)
    legacy = receipt(audit.UPGRADE_V02)
    assert [n["transaction"] for n in check(legacy)["policyload_notices"]] == list(audit.UPGRADE_V02)
    reject(upgrade.replace('sw="isg-0.3.0-', 'sw="isg-0.2.0-', 1))
    cold_boot_and_missing_notices()
    # A second record sharing a valid notification's serial remains separately accountable.
    denial = record("USER_AVC", 6, "avc:  denied  { read }")
    lines = upgrade.splitlines(True)
    lines.insert(next(i for i, line in enumerate(lines) if line.startswith("type=USER_AVC")) + 1, denial)
    output = io.StringIO()
    with contextlib.redirect_stdout(output):
        try:
            audit.check(lines, tag+"-begin", tag+"-end", identity, lost_start=0, lost_end=0)
        except ValueError:
            pass
        else:
            raise AssertionError("accepted a real denial alongside native policyload notifications")
    result = json.loads(output.getvalue().splitlines()[-1])
    assert len(result["policyload_notices"]) == len(audit.UPGRADE) and result["raw_user_avc"] == len(audit.UPGRADE) + 1
    assert result["denied"] == result["other_avc_or_user_avc"] == 1 and result["unexpected_records"][0]["raw"] == denial.rstrip()
    strict = mark(1, tag+"-begin") + mark(25, tag+"-end")
    assert check(strict, legacy=False, steady=True)["raw_avc"] == 0
    managed = tag + "-managed"
    inner = ("managed-begin", "restart-begin", "steady-begin", "steady-end", "held-begin", "held-end", "restart-end", "managed-end")
    def managed_report(order):
        records = [mark(i, tag + "-" + edge) for i, edge in enumerate(order, 1)]
        with contextlib.redirect_stdout(io.StringIO()):
            return audit.check(records, managed + "-begin", managed + "-end", steady=True, lost_start=0, lost_end=0)
    assert len(managed_report(inner)["nested_marker_serials"]) == 6
    for wrong in (inner[:5] + inner[6:], inner[:3] + (inner[4], inner[3]) + inner[5:]):
        try:
            managed_report(wrong)
        except ValueError:
            continue
        raise AssertionError("accepted a missing or unordered runtime boundary")
    reject(raw, legacy=False)
    reject(strict, legacy=False, lost=1)
    for invalid in (False, 0.0, "0", None):
        reject(strict, legacy=False, steady=True, lost_start=invalid)
        reject(strict, legacy=False, steady=True, lost=invalid)
    reject(raw, legacy=False, steady=True)
    for old, new in (("pid=77 uid=81", "pid=78 uid=81"), ("uid=81 auid=", "uid=22 auid="),
                     ("sauid=81", "sauid=82"), ("system_dbusd_t", "unconfined_t"),
                     ("/usr/bin/dbus-daemon", "/tmp/dbus-daemon"), ("notice (seqno=5)", "notice (seqno=4)"),
                     ("notice (seqno=6)", "notice (seqno=5)"), ("notice (seqno=5)", "notice denied (seqno=5)"),
                     ("avc:  received", "avc: received"), ("terminal=?'", "terminal=? extra=x'"),
                     ("lsm=selinux res=1", "lsm=selinux res=0"), ("success=yes", "success=no"),
                     ('exe="/usr/sbin/load_policy"', 'exe="/tmp/load_policy"'), ("syscall=1 ", "syscall=2 "),
                     ("auid=1000 ses=6 lsm=", "auid=1000 ses=7 lsm="), ("candidate-erase-commit-6", "candidate-erase-commit-7"),
                     ('op=remove sw=', 'op=install sw='), ('res=success\'\n', 'res=failed\'\n')):
        assert old in raw
        reject(raw.replace(old, new, 1))
    for kind, message in (("AVC", "avc:  granted  { read }"), ("USER_AVC", "avc:  denied  { read }"),
                          ("MAC_POLICY_LOAD", "auid=1000 ses=6 lsm=selinux res=1")):
        extra = record(kind, 24, message)
        reject(raw.replace(mark(25, tag+"-end"), extra + mark(25, tag+"-end")))
        reject(strict.replace(mark(25, tag+"-end"), extra + mark(25, tag+"-end")), legacy=False, steady=True)
    workspace_version_and_validation()
    parameterized_lifecycles()
    policy_state_and_runtime_persistence()
    cli_and_runtime_parser_checks()
    print("Strict raw-zero, delayed legitimate D-Bus notification, and audit rejection cases passed.")


if __name__ == "__main__":
    main()
