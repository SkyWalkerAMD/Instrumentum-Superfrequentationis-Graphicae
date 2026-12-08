"""Exercise the Rocky 8 exception and strict raw-zero windows without a policy reload."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path


spec = importlib.util.spec_from_file_location("package_audit", Path(__file__).with_name("test-package-audit.py"))
audit = importlib.util.module_from_spec(spec)
spec.loader.exec_module(audit)
tag = "isg-package-10-100"
identity = dict(pid=77, uid=81, context="system_u:system_r:system_dbusd_t:s0")


def record(kind, serial, body):
    return "type={} msg=audit(1000.{:03d}:{}): {}\n".format(kind, serial, serial, body)


def mark(serial, name):
    return record("USER", serial, "pid=8 uid=0 auid=1000 ses=6 msg='text={} exe=\"/usr/sbin/auditctl\" "
                  "hostname=? addr=? terminal=? res=success'".format(name))


def receipt(plan=audit.FRESH, start_generation=4, decisions=False, cold=False):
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
            version = audit.transaction_version(op, plan)
            data += record("SOFTWARE_UPDATE", first+2, "pid=8 uid=0 auid=1000 ses=6 msg='op={} "
                           "sw=\"isg-{}-1.el8.x86_64\" sw_type=rpm root_dir=\"/\" comm=\"dnf\" res=success'".format(action, version))
        data += mark(first+3, "{}-tx-{}-commit-{}".format(tag, op, post))
        # Real D-Bus delivery may follow the successful package command.
        data += record("USER_AVC", first+4, "pid=77 uid=81 auid=4294967295 ses=4294967295 subj={} "
                       "msg='avc:  received policyload notice (seqno={})  exe=\"/usr/bin/dbus-daemon\" "
                       "sauid=81 hostname=? addr=? terminal=?'".format(identity["context"], seq))
    return data + mark(5 + 10*len(plan), tag+"-end")


def check(data, legacy=True, steady=False, lost=0, lost_start=0):
    with contextlib.redirect_stdout(io.StringIO()):
        return audit.check(io.StringIO(data), tag+"-begin", tag+"-end", identity if legacy else None,
                           steady, lost_start=lost_start, lost_end=lost)


def reject(data, **args):
    try:
        check(data, **args)
    except ValueError:
        return
    raise AssertionError("unexpectedly accepted " + repr(args))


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
    print("Strict raw-zero, delayed legitimate D-Bus notification, and audit rejection cases passed.")


if __name__ == "__main__":
    main()
