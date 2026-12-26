"""Verify bounded raw Linux audit evidence from an installed-package test."""

import argparse
import collections
import ctypes
import datetime
import hashlib
import json
import os
import re
import runpy
import shlex
import subprocess
import sys
import tempfile
import time
from decimal import Decimal
from pathlib import Path


HEADER = re.compile(r"^(?:node=(\S+) )?type=(\S+) msg=audit\(([0-9]+\.[0-9]+):([0-9]+)\): (.*)$")
MARKER = re.compile(r"\bmsg='(?:text=)?([^ '\"]+) exe=\"/usr/sbin/auditctl\" hostname=\? addr=\? terminal=\? res=success'$")
NOTICE = re.compile(
    r"pid=([1-9][0-9]*) uid=([0-9]+) auid=4294967295 ses=4294967295 subj=([^ ]+) "
    r"msg='avc:  received policyload notice \(seqno=([1-9][0-9]*)\)  "
    r"exe=\"/usr/bin/dbus-daemon\" sauid=([0-9]+) hostname=\? addr=\? terminal=\?'"
)
ENRICHMENT = 'UID="dbus" AUID="unset" SAUID="dbus"'
UPGRADE = ("baseline-install", "candidate-upgrade", "baseline-downgrade", "baseline-erase",
           "candidate-fresh-install", "candidate-erase")
UPGRADE_V02 = ("compat-before-baseline", "baseline-install", "candidate-upgrade", "compat-after-upgrade",
               "compat-before-rollback", "baseline-downgrade", "baseline-erase", "compat-after-rollback",
               "candidate-fresh-install", "candidate-erase")
FRESH = ("candidate-install", "candidate-erase")
RPM_TRANSACTIONS = {
    "baseline-install": "install", "candidate-upgrade": "update",
    "baseline-downgrade": "update", "baseline-erase": "remove",
    "candidate-fresh-install": "install", "candidate-install": "install", "candidate-erase": "remove",
}
Event = collections.namedtuple("Event", "node kind timestamp serial body extra raw")
RUNTIME_WINDOWS = ("managed", "restart", "steady", "held")
RUNTIME_ACTIONS = ("--start-runtime", "--end-runtime", "--sample-runtime")
VERSION_RE = re.compile(r"^[0-9]+(?:\.[0-9]+)+(?:[+~.][a-zA-Z0-9.]+)?$")


def validate_version(value):
    if not isinstance(value, str) or not VERSION_RE.fullmatch(value) or ".." in value or value.endswith("."):
        raise ValueError("invalid package version: {!r}".format(value))
    return value


def workspace_version(repo_root=None):
    root = Path(__file__).resolve().parents[1] if repo_root is None else Path(repo_root)
    manifest = root / "Cargo.toml"
    in_workspace_package = False
    found = []
    for raw_line in manifest.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            header = re.fullmatch(r"\[\s*([^\[\]]+?)\s*\](?:\s*#.*)?", line)
            in_workspace_package = bool(header and header.group(1) == "workspace.package")
            continue
        if in_workspace_package:
            match = re.fullmatch(r'version\s*=\s*(?:"([^"\r\n]+)"|\'([^\'\r\n]+)\')(?:\s*#.*)?', line)
            if match:
                found.append(match.group(1) if match.group(1) is not None else match.group(2))
    if len(found) != 1:
        raise ValueError("cannot determine unique [workspace.package].version from {}".format(manifest))
    return validate_version(found[0])


def command(*args):
    return subprocess.check_output(args, universal_newlines=True, timeout=30).strip()


def digest(path):
    result = hashlib.sha256()
    with open(str(path), "rb") as stream:
        for chunk in iter(lambda: stream.read(131072), b""):
            result.update(chunk)
    return result.hexdigest()


def policy_sequence():
    lib = ctypes.CDLL("libselinux.so.1", use_errno=True)
    if lib.selinux_status_open(0) != 0:
        raise OSError(ctypes.get_errno(), "cannot open kernel SELinux status page")
    try:
        value = lib.selinux_status_policyload()
        if value < 0 or lib.selinux_status_getenforce() != 1:
            raise ValueError("kernel policy sequence unavailable or SELinux not Enforcing")
        return value
    finally:
        lib.selinux_status_close()


def policy_observation():
    # The mmap status page starts at zero when first allocated. The kernel's
    # own access decision carries the current policy generation even then.
    page = policy_sequence()
    api = runpy.run_path(str(Path(__file__).resolve().parents[1] / "packaging/selinux/check-provider-policy.py"))
    lib = api["kernel_policy"]()
    context = Path("/proc/self/attr/current").read_bytes().rstrip(b"\0\n")
    cls = lib.string_to_security_class(b"process")
    perm = lib.string_to_av_perm(cls, b"getattr")
    decision = api["Decision"]()
    if not cls or not perm or not context:
        raise ValueError("cannot determine the native SELinux process query")
    if lib.security_compute_av_flags_raw(context, context, cls, perm, ctypes.byref(decision)) < 0:
        raise OSError(ctypes.get_errno(), "cannot read the live SELinux access decision")
    if page != policy_sequence() or not decision.seqno:
        raise ValueError("kernel policy changed during the transaction boundary observation")
    return page, decision.seqno


def dbus_identity():
    import pwd

    with open("/etc/os-release") as f:
        release = dict(line.strip().split("=", 1) for line in f if re.match(r"^[A-Z_]+=", line))
    if (shlex.split(release["ID"]) != ["rocky"] or
            shlex.split(release["VERSION_ID"])[0].split(".")[0] != "8" or
            command("rpm", "-q", "--qf", "%{VERSION}", "rocky-release").split(".")[0] != "8"):
        raise ValueError("the native D-Bus notice exception requires Rocky Linux 8")
    exe = "/usr/bin/dbus-daemon"
    package = command("rpm", "-qf", "--qf", "%{NAME} %{FILEDIGESTALGO}", exe)
    files = command("rpm", "-qf", "--qf", "[%{FILENAMES}\\t%{FILEDIGESTS}\\n]", exe)
    expected = [line.split("\t")[1] for line in files.splitlines() if line.startswith(exe + "\t")]
    if package != "dbus-daemon 8" or expected != [digest(exe)]:
        raise ValueError("system D-Bus executable differs from the distribution RPM")
    pid = int(command("systemctl", "show", "-p", "MainPID", "--value", "dbus.service"))
    proc = Path("/proc") / str(pid)
    context = (proc / "attr/current").read_bytes().rstrip(b"\0\n").decode("ascii")
    uid = pwd.getpwnam("dbus").pw_uid
    user = [line.split()[1:] for line in (proc / "status").read_text().splitlines() if line.startswith("Uid:")]
    if (pid <= 1 or uid <= 0 or not os.path.samefile(str(proc / "exe"), exe) or
            not re.fullmatch(r"system_u:system_r:system_dbusd_t:s0(?::[^ ]+|-s0:[^ ]+)?", context) or
            user != [[str(uid)] * 4]):
        raise ValueError("systemd MainPID is not the expected distribution dbus-daemon identity")
    birth = (proc / "stat").read_text().rsplit(") ", 1)[1].split()[19]
    return dict(event="isg_rocky8_distribution_dbus_identity", pid=pid, uid=uid, context=context,
                start_ticks=birth, exe=exe, rpm_package=package.split()[0], sha256=expected[0])


def events(stream):
    for line in stream:
        raw = line.rstrip("\r\n")
        if raw in ("", "----"):
            continue
        match = HEADER.fullmatch(raw)
        if not match:
            raise ValueError("malformed raw audit record: " + raw)
        node, kind, timestamp, serial, payload = match.groups()
        body, _, enrichment = payload.partition("\x1d")
        yield Event(node, kind, timestamp, int(serial), body, enrichment, raw)


def marker(event):
    if event.kind == "USER" and re.match(r"^pid=[1-9][0-9]* uid=0 ", event.body):
        match = MARKER.search(event.body)
        return match.group(1) if match else None
    return None


def utc(event):
    sec, fraction = event.timestamp.split(".")
    return datetime.datetime.fromtimestamp(int(sec), datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.") + fraction + "Z"


def fields(body):
    result = {}
    for value in shlex.split(body):
        key, sep, item = value.partition("=")
        if not sep or key in result:
            raise ValueError("malformed or duplicate kernel audit field in " + body)
        result[key] = item
    return result


def prove_load(load, syscalls):
    proof = [e for e in syscalls if (e.node, e.serial, e.timestamp) == (load.node, load.serial, load.timestamp)]
    if len(proof) != 1:
        raise ValueError("missing or duplicate policy-load syscall at serial {}".format(load.serial))
    mac, call = fields(load.body), fields(proof[0].body)
    required = dict(arch="c000003e", syscall="1", success="yes", uid="0", euid="0",
                    comm="load_policy", exe="/usr/sbin/load_policy")
    if (mac.get("lsm") != "selinux" or mac.get("res") != "1" or
            any(call.get(k) != v for k, v in required.items()) or int(call.get("exit", "-1")) <= 0 or
            any(k not in mac or mac[k] != call.get(k) for k in ("auid", "ses"))):
        raise ValueError("unsuccessful or unauthenticated SELinux load: " + load.raw)
    return proof[0]


def resolve_versions(plan, candidate_version=None, baseline_version=None):
    if plan not in (FRESH, UPGRADE, UPGRADE_V02):
        raise ValueError("unknown transaction plan: {!r}".format(plan))
    candidate = validate_version(candidate_version) if candidate_version is not None else workspace_version()
    if plan == FRESH:
        if baseline_version is not None:
            raise ValueError("baseline version is not valid for a fresh install lifecycle")
        return candidate, None
    if plan == UPGRADE_V02:
        if baseline_version is not None:
            baseline = validate_version(baseline_version)
            if baseline != "0.2.0":
                raise ValueError(
                    "v0.2 compatibility lifecycle requires baseline version 0.2.0, got {!r}".format(baseline)
                )
        else:
            baseline = "0.2.0"
    else:
        if baseline_version is not None:
            baseline = validate_version(baseline_version)
            if baseline == "0.2.0":
                raise ValueError("baseline version 0.2.0 requires the v0.2 compatibility lifecycle")
        else:
            baseline = "0.3.0"
    if baseline == candidate:
        raise ValueError("baseline version {!r} must differ from candidate version {!r}".format(baseline, candidate))
    return candidate, baseline


def transaction_version(operation, plan, candidate_version=None, baseline_version=None):
    candidate, baseline = resolve_versions(plan, candidate_version, baseline_version)
    if operation.startswith("baseline-"):
        if baseline is None:
            raise ValueError("baseline operation {!r} is not valid for a fresh lifecycle".format(operation))
        return baseline
    if operation.startswith("candidate-"):
        return candidate
    raise ValueError("unexpected RPM transaction operation: {!r}".format(operation))


def rpm_transaction(operation, updates, actor, plan, candidate_version=None, baseline_version=None):
    if operation not in RPM_TRANSACTIONS:
        return None
    action = RPM_TRANSACTIONS[operation]
    version = transaction_version(operation, plan, candidate_version=candidate_version, baseline_version=baseline_version)
    matching = []
    for update in updates:
        origin = fields(update.body)
        data = fields(origin.get("msg", ""))
        if (origin.get("uid") == "0" and all(origin.get(k) == actor[k] for k in ("auid", "ses")) and
                data.get("op") == action and data.get("sw_type") == "rpm" and data.get("root_dir") == "/" and
                data.get("comm") == "dnf" and data.get("res") == "success" and
                re.fullmatch("isg-" + re.escape(version) + r"-[^\s]+\.x86_64", data.get("sw", ""))):
            matching.append(update)
    if len(matching) != 1:
        raise ValueError("expected one successful native RPM database update for " + operation)
    return matching[0]


def rocky_notices(selected, tag, identity, errors, transactions, candidate_version=None, baseline_version=None):
    tx_marker = re.compile(re.escape(tag) + r"-tx-([a-z0-9-]+)-(begin|commit)-([0-9]+)(?:-avd-([0-9]+))?")
    boundaries, order = {}, []
    for e in selected:
        name = marker(e) or ""
        if not name.startswith(tag + "-tx-"):
            continue
        match = tx_marker.fullmatch(name)
        if not match:
            raise ValueError("invalid transaction marker " + name)
        operation, edge, page, decision = match.groups()
        if (operation, edge) in boundaries:
            raise ValueError("duplicate transaction marker " + name)
        boundaries[operation, edge] = (e, int(page), int(decision) if decision is not None else None)
        order.append((operation, edge))
    plan = FRESH
    if ("baseline-install", "begin") in order:
        plan = UPGRADE_V02 if ("compat-before-baseline", "begin") in order else UPGRADE
    if order != [(op, edge) for op in plan for edge in ("begin", "commit")]:
        raise ValueError("incomplete or unexpected package/policy transaction order: {!r}".format(order))
    if len({decision is None for _, _, decision in boundaries.values()}) != 1:
        raise ValueError("missing native access-decision generation at a transaction boundary")
    resolved_candidate, resolved_baseline = resolve_versions(plan, candidate_version, baseline_version)
    loads = [e for e in selected if e.kind == "MAC_POLICY_LOAD"]
    calls = [e for e in selected if e.kind == "SYSCALL"]
    avcs = [e for e in selected if e.kind == "USER_AVC"]
    by_sequence, notices, previous = {}, [], None
    for op in plan:
        first, pre_page, pre_decision = boundaries[op, "begin"]
        last, post_page, post_decision = boundaries[op, "commit"]
        # Older complete receipts contain only positive status-page values.
        pre = pre_page if pre_decision is None else pre_decision
        post = post_page if post_decision is None else post_decision
        cold = previous is None and pre_page == 0 and pre_decision == 1
        within = [e for e in loads if first.serial < e.serial < last.serial]
        if (pre <= 0 or (pre_page != pre and not cold) or post_page != post or post != pre + 1 or
                (previous is not None and previous != pre) or len(within) != 1):
            raise ValueError("expected one consecutive successful kernel policy load for " + op)
        previous = post
        load = within[0]
        syscall = prove_load(load, calls)
        actor = fields(first.body.partition(" msg=")[0])
        completed = fields(last.body.partition(" msg=")[0])
        loader = fields(load.body)
        if any(actor.get(k) != loader.get(k) or actor.get(k) != completed.get(k) for k in ("auid", "ses")):
            raise ValueError("kernel policy loader does not belong to the authorized session for " + op)
        rpm = rpm_transaction(op, [e for e in selected if e.kind == "SOFTWARE_UPDATE" and
                                   first.serial < e.serial < last.serial], actor, plan,
                              candidate_version=resolved_candidate, baseline_version=resolved_baseline)
        observation = dict(transaction=op, transaction_begin=first.serial, transaction_commit=last.serial,
                           status_page_before=pre_page, status_page_after=post_page, decision_before=pre_decision,
                           decision_after=post_decision, expected_notice_seqno=post, load_serial=load.serial,
                           load_utc=utc(load), load_raw=load.raw, syscall_raw=syscall.raw, notice_serial=None,
                           rpm_serial=rpm.serial if rpm else None, rpm_raw=rpm.raw if rpm else None)
        transactions.append(observation)
        by_sequence[post] = (observation, load)
    if len(by_sequence) != len(loads):
        raise ValueError("policy load outside an authorized transaction")
    last_sequence = -1
    for e in avcs:
        match = NOTICE.fullmatch(e.body)
        if (not match or e.extra not in ("", ENRICHMENT) or
                (int(match.group(1)), int(match.group(2)), match.group(3), int(match.group(5))) !=
                (identity["pid"], identity["uid"], identity["context"], identity["uid"])):
            errors.append("unexpected USER_AVC at serial {}".format(e.serial))
            continue
        sequence = int(match.group(4))
        if sequence not in by_sequence or sequence <= last_sequence:
            errors.append("unmatched, duplicate, or out-of-order policy sequence at serial {}".format(e.serial))
            continue
        observation, load = by_sequence[sequence]
        if e.serial <= load.serial or Decimal(e.timestamp) < Decimal(load.timestamp):
            errors.append("notification preceded its kernel load at serial {}".format(e.serial))
            continue
        last_sequence = sequence
        # Delivery is asynchronous. The kernel's sequence measured on each side
        # of this successful transaction identifies a late notice as well.
        observation["notice_serial"] = e.serial
        notices.append(dict(observation, raw=e.raw, utc=utc(e), serial=e.serial, seqno=sequence))
    missing = [tx["expected_notice_seqno"] for tx in transactions if tx["notice_serial"] is None]
    if missing:
        errors.append("missing native D-Bus policy notification for kernel sequence(s) {}".format(missing))
    return notices


def check(stream, start, end, identity=None, steady=False, lost_start=None, lost_end=None,
          receipt=None, edges=None, stop_evidence=None, candidate_version=None, baseline_version=None):
    if candidate_version is not None:
        candidate_version = validate_version(candidate_version)
    if baseline_version is not None:
        baseline_version = validate_version(baseline_version)
        if steady:
            raise ValueError("baseline version is not valid for fixed-policy runtime")
        resolved_candidate = candidate_version if candidate_version is not None else workspace_version()
        if baseline_version == resolved_candidate:
            raise ValueError("baseline version {!r} must differ from candidate version {!r}".format(
                baseline_version, resolved_candidate))
    # Keep each raw record intact. Python splitlines() would split auditd's 0x1d delimiter.
    records = list(events(stream))
    marks = [[e for e in records if marker(e) == name] for name in (start, end)]
    if any(len(m) != 1 for m in marks):
        raise ValueError("missing or duplicate audit boundary")
    first, last = marks[0][0], marks[1][0]
    if first.serial >= last.serial or first.node != last.node:
        raise ValueError("invalid audit boundaries")
    selected = [e for e in records if first.serial < e.serial < last.serial]
    if any(e.node != first.node for e in selected):
        raise ValueError("mixed audit hosts in kernel window")
    avcs = [e for e in selected if e.kind in ("AVC", "USER_AVC")]
    counts = collections.Counter(e.kind for e in avcs)
    for e in avcs:
        print("Raw {} {} {}".format(e.kind, utc(e), e.raw))
    denied = sum(bool(re.search(r"\bavc:\s*denied\b", e.body, re.I)) for e in avcs)
    errors, notices, transactions = [], [], []
    if any(type(value) is not int or value != 0 for value in (lost_start, lost_end)):
        errors.append("invalid kernel audit loss counts {} to {}".format(lost_start, lost_end))
    loads = [e.serial for e in selected if e.kind == "MAC_POLICY_LOAD"]
    if steady and loads:
        errors.append("kernel policy reloaded during fixed-policy runtime")
    if edges and edges[0]["policyload_sequence"] != edges[1]["policyload_sequence"]:
        errors.append("kernel policy sequence changed across the runtime markers")
    if identity is not None:
        if steady or not start.endswith("-begin") or end != start[:-6] + "-end":
            raise ValueError("legacy D-Bus exception requires the complete package lifecycle")
        try:
            notices = rocky_notices(selected, start[:-6], identity, errors, transactions,
                                    candidate_version=candidate_version, baseline_version=baseline_version)
        except ValueError as err:
            errors.append(str(err))
    other = len(avcs) - len(notices)
    matched = collections.Counter(n["raw"] for n in notices)
    unexpected = []
    for e in avcs:
        if matched[e.raw]:
            matched[e.raw] -= 1
        else:
            unexpected.append(dict(serial=e.serial, utc=utc(e), kind=e.kind, raw=e.raw))
    interval = next((w for w in RUNTIME_WINDOWS if start.endswith("-" + w + "-begin")), "steady")
    report = dict(event="isg_package_{}_audit".format(interval if steady else "lifecycle"),
                  begin_serial=first.serial, end_serial=last.serial, raw_avc=counts["AVC"],
                  raw_user_avc=counts["USER_AVC"], policyload_notices=notices, other_avc_or_user_avc=other,
                  denied=denied, lost_start=lost_start, lost_end=lost_end, policy_load_serials=loads,
                  unexpected_records=unexpected, errors=errors)
    if identity is not None:
        report.update(policy_transactions=transactions, kernel_load_count=len(loads),
                      matched_notice_count=len(notices), missing_notice_seqnos=[
                          tx["expected_notice_seqno"] for tx in transactions if tx["notice_serial"] is None])
    if edges:
        report["policyload_sequence_start"] = edges[0]["policyload_sequence"]
        report["policyload_sequence_end"] = edges[1]["policyload_sequence"]
    if stop_evidence is not None:
        details, error = stop_evidence
        report.update(details)
        if error:
            errors.append(error)
    if steady and interval == "managed":
        tag = start[:-len("-managed-begin")]
        nested = [tag + "-" + edge for edge in ("restart-begin", "steady-begin", "steady-end", "held-begin",
                                                 "held-end", "restart-end")]
        child_marks = [[e.serial for e in selected if marker(e) == name] for name in nested]
        serials = [m[0] for m in child_marks if len(m) == 1]
        if len(serials) != len(nested) or any(a >= b for a, b in zip(serials, serials[1:])):
            errors.append("missing, duplicate or unordered fixed-policy child window markers")
        else:
            report["nested_marker_serials"] = dict(zip(nested, serials))
    if receipt is not None:
        Path(receipt).write_text(json.dumps(report, sort_keys=True) + "\n")
    print(json.dumps(report, sort_keys=True))
    if errors or denied or other:
        raise ValueError("package audit failed: " + "; ".join(errors or ["unexpected AVC or USER_AVC"]))
    label = "fixed-policy runtime" if steady else "package lifecycle"
    print("Enforcing {} audit serials {}..{}: AVC={} USER_AVC={}".format(
        label, first.serial, last.serial, counts["AVC"], counts["USER_AVC"]))
    return report


def audit_lost():
    status = dict(line.split(None, 1) for line in command("auditctl", "-s").splitlines() if " " in line)
    if status.get("enabled") not in ("1", "2") or not re.fullmatch(r"[0-9]+", status.get("lost", "")):
        raise ValueError("cannot read a loss counter from active kernel auditing")
    return int(status["lost"])


def runtime_marker(tag, directory, edge):
    window, side = edge.rsplit("-", 1)
    if window not in RUNTIME_WINDOWS or side not in ("begin", "end"):
        raise ValueError("unknown runtime audit boundary " + edge)
    marker_name = tag + "-" + edge
    if side == "end":
        command("auditctl", "-m", marker_name)
    status = dict(marker=marker_name, lost=audit_lost(), policyload_sequence=policy_sequence())
    if side == "begin":
        command("auditctl", "-m", marker_name)
    with (Path(directory) / (edge + ".edge.json")).open("x") as artifact:
        artifact.write(json.dumps(status, sort_keys=True) + "\n")


def stop_receipts(directory, tag):
    names = ("runtime-inputs.json", "runtime-sample.json", "stop-bus-methods.log", "stop-observer-peers.json",
             "stop-job-bus.log", "stop-job.json")
    details = {"evidence_sha256": {name: digest(directory / name) for name in names if (directory / name).is_file()}}
    try:
        if len(details["evidence_sha256"]) != len(names):
            raise ValueError("incomplete explicit StopUnit evidence")
        inputs, sample, held = [json.loads((directory / name).read_text()) for name in (names[0], names[1], names[-1])]
        if inputs["tag"] != tag or held["passed"] is not True or held["core_rpm"] != inputs["core_rpm"]:
            raise ValueError("StopUnit did not succeed on this installed core RPM")
        for role, name in (("controller", "isgd"), ("provider", "isgctl")):
            process = held[role]["peer"]
            digest_value = inputs["release_elf_sha256"][name]
            if (process["pid"] != sample[role + "_pid"] or process["exe_sha256"] != digest_value or
                    held["rpm_payload_sha256"][process["exe"]] != digest_value):
                raise ValueError("StopUnit process differs from the observed {} or its release ELF".format(role))
        job = held["job"]
        if job["job_path"] != "/org/freedesktop/systemd1/job/{}".format(job["job"]) or not job["method_serial"]:
            raise ValueError("invalid observed StopUnit job")
        details["stop_unit"] = dict(job=job["job"], job_path=job["job_path"], method_serial=job["method_serial"],
                                    provider_invocation=held["provider"]["unit"]["InvocationID"],
                                    sender=held["sender"], target=held["target"], core_rpm_sha256=inputs["core_rpm_sha256"])
    except (KeyError, TypeError, ValueError) as exc:
        return details, str(exc)
    return details, None


def verify_runtime(tag, directory, interval):
    if interval not in RUNTIME_WINDOWS:
        raise ValueError("unknown runtime window")
    directory = Path(directory)
    edges = []
    for side in ("begin", "end"):
        edge = interval + "-" + side
        state = json.loads((directory / (edge + ".edge.json")).read_text())
        if state["marker"] != tag + "-" + edge:
            raise ValueError("runtime receipt does not match its marker")
        edges.append(state)
    evidence = stop_receipts(directory, tag) if interval == "held" else None
    check(sys.stdin, edges[0]["marker"], edges[1]["marker"], steady=True, lost_start=edges[0]["lost"],
          lost_end=edges[1]["lost"], receipt=directory / (interval + ".json"), edges=edges, stop_evidence=evidence)


def boot_id():
    return Path("/proc/sys/kernel/random/boot_id").read_text().strip()


def policy_state(directory, candidate_version=None):
    expected_version = validate_version(candidate_version) if candidate_version is not None else workspace_version()
    if command("getenforce") != "Enforcing" or command("rpm", "-q", "--qf", "%{VERSION}", "isg") != expected_version:
        raise ValueError("steady runtime requires the installed Enforcing v{} package".format(expected_version))
    modules = [line.split() for line in command("semodule", "-s", "targeted", "-lfull").splitlines()]
    main = [row for row in modules if len(row) >= 2 and row[1] == "isg"]
    if (len(main) != 1 or main[0][0] != "200" or "disabled" in main[0] or
            any(len(row) >= 2 and row[1] == "isg_v02_nss" for row in modules)):
        raise ValueError("the shipped ISG policy must be active alone at priority 200")
    package_sha = digest("/usr/share/selinux/packages/isg.pp")
    with tempfile.TemporaryDirectory(dir=str(directory)) as temp:
        subprocess.check_call(["semodule", "-s", "targeted", "-X", "200", "-H", "-E", "isg"], cwd=temp)
        if digest(Path(temp) / "isg.pp") != package_sha:
            raise ValueError("active policy-store module differs from the core RPM payload")
    lost = audit_lost()
    if lost != 0:
        raise ValueError("kernel auditing must be enabled with zero lost records")
    return dict(kernel_policy_sha256=digest("/sys/fs/selinux/policy"), rpm_module_sha256=package_sha,
                policyload_sequence=policy_sequence(), lost=lost,
                boot_id=boot_id())


def main_pid(unit, executable):
    pid = int(command("systemctl", "show", "--property=MainPID", "--value", unit))
    if pid <= 1 or not os.path.samefile("/proc/{}/exe".format(pid), executable):
        raise ValueError("unexpected active executable for " + unit)
    return pid


def sample_cli():
    cli = ["/usr/bin/isgctl", "--socket", "/run/isg/isgd.sock", "--json"]
    who = json.loads(command(*(cli + ["whoami"])))
    caps = json.loads(command(*(cli + ["probe-caps"])))
    provider = json.loads(command(*(cli + ["plugin", "status", "--provider", "labpsu"])))
    if not (who.get("sim_mode") is True and caps.get("devices") and provider.get("provider") == "labpsu" and
            provider.get("online") is True and provider.get("protocol_version") == 2 and
            provider.get("source_count") == 16 and provider.get("last_poll_mono_ns") is not None):
        raise ValueError("installed simulator or managed v2 replay provider failed its read-only query")
    return dict(whoami=who, device_count=len(caps["devices"]), plugin=provider)


def runtime_inputs(tag, directory, rpm, release):
    release = Path(release)
    fmt = "%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}"
    package = command("rpm", "-qp", "--qf", fmt, rpm)
    if package != command("rpm", "-q", "--qf", fmt, "isg"):
        raise ValueError("runtime RPM differs from the installed core package")
    executables = {name: digest(release / name) for name in ("isgd", "isgctl", "isg-sim", "isg-gui", "isg-compute-worker")}
    installed = {}
    for path in ("/usr/sbin/isgd", "/usr/bin/isgctl", "/usr/bin/isg-sim", "/usr/libexec/isg/plugins/isgctl",
                 "/usr/libexec/isg/isg-compute-worker"):
        installed[path] = digest(path)
        if installed[path] != executables[Path(path).name] or command("rpm", "-qf", "--qf", fmt, path) != package:
            raise ValueError("installed payload differs from the release: " + path)
    build = dict(line.split("=", 1) for line in (release / "BUILD-INFO").read_text().splitlines())
    result = dict(event="isg_package_runtime_inputs", tag=tag, core_rpm=package, core_rpm_sha256=digest(rpm),
                  release_elf_sha256=executables, installed_elf_sha256=installed,
                  rust_inputs_sha256=build["rust_inputs_sha256"], release_recipe_sha256=build["release_recipe_sha256"])
    (directory / "runtime-inputs.json").write_text(json.dumps(result, sort_keys=True) + "\n")
    print(json.dumps(result, sort_keys=True))


def runtime(action, tag, directory, pids, candidate_version=None):
    directory = Path(directory)
    snapshot = directory / "runtime-before-restart.json"
    if action == "--start-runtime":
        expected_version = validate_version(candidate_version) if candidate_version is not None else workspace_version()
        runtime_marker(tag, directory, "restart-begin")
        state = dict(candidate_version=expected_version, policy=policy_state(directory, expected_version),
                     controller_pid=main_pid("isgd.service", "/usr/sbin/isgd"))
        snapshot.write_text(json.dumps(state, sort_keys=True) + "\n")
        if pids:
            runtime_inputs(tag, directory, *pids)
        return
    requested_version = validate_version(candidate_version) if candidate_version is not None else None
    original = json.loads(snapshot.read_text())
    expected_version = validate_version(original["candidate_version"])
    if action == "--end-runtime":
        try:
            if requested_version is not None and requested_version != expected_version:
                raise ValueError("runtime candidate version {!r} does not match recorded {!r}".format(
                    requested_version, expected_version))
            if policy_state(directory, expected_version) != original["policy"]:
                raise ValueError("installed or kernel policy changed across the service restart")
        finally:
            runtime_marker(tag, directory, "restart-end")
        return
    if requested_version is not None and requested_version != expected_version:
        raise ValueError("runtime candidate version {!r} does not match recorded {!r}".format(
            requested_version, expected_version))
    before_policy = policy_state(directory, expected_version)
    if before_policy != original["policy"]:
        raise ValueError("installed or kernel policy changed across the service restart")
    controller, provider = map(int, pids)
    provider_unit = "isg-plugin-labpsu.service"
    helper = "/usr/libexec/isg/plugins/isgctl"
    if (controller == original["controller_pid"] or controller != main_pid("isgd.service", "/usr/sbin/isgd") or
            provider != main_pid(provider_unit, helper)):
        raise ValueError("fixed-policy runtime requires a freshly restarted controller and a managed provider")
    sample_cli()  # Require the actual service and provider to be ready before the steady marker.
    runtime_marker(tag, directory, "steady-begin")
    begin = time.monotonic()
    before = sample_cli()
    time.sleep(15)
    after = sample_cli()
    elapsed = time.monotonic() - begin
    after_policy = policy_state(directory, expected_version)
    final_pid = main_pid("isgd.service", "/usr/sbin/isgd")
    if (controller != final_pid or provider != main_pid(provider_unit, helper) or
            after_policy != before_policy or elapsed < 15):
        raise ValueError("runtime process or kernel policy changed within the steady sample")
    runtime_marker(tag, directory, "steady-end")
    result = dict(event="isg_package_fixed_policy_sample", elapsed_seconds=elapsed, before=before, after=after,
                  old_controller_pid=original["controller_pid"], controller_pid=controller, provider_pid=provider,
                  final_controller_pid=final_pid, policy_before_restart=original["policy"],
                  policy_before=before_policy, policy_after=after_policy)
    (directory / "runtime-sample.json").write_text(json.dumps(result, sort_keys=True) + "\n")
    print(json.dumps(result, sort_keys=True))


def is_runtime_invocation(argv):
    if not argv:
        return False
    if argv[0] in RUNTIME_ACTIONS:
        return True
    if argv[0] == "--candidate-version" and len(argv) >= 3 and argv[2] in RUNTIME_ACTIONS:
        return True
    if argv[0].startswith("--candidate-version=") and len(argv) >= 2 and argv[1] in RUNTIME_ACTIONS:
        return True
    return False


def parse_runtime_cli(argv):
    action = None
    candidate_version = None
    positional = []
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg in RUNTIME_ACTIONS:
            if action is not None:
                raise ValueError("multiple runtime actions specified")
            action = arg
            i += 1
        elif arg == "--candidate-version":
            if candidate_version is not None:
                raise ValueError("duplicate --candidate-version option")
            if i + 1 >= len(argv):
                raise ValueError("--candidate-version requires a value")
            candidate_version = argv[i + 1]
            i += 2
        elif arg.startswith("--candidate-version="):
            if candidate_version is not None:
                raise ValueError("duplicate --candidate-version option")
            candidate_version = arg.split("=", 1)[1]
            i += 1
        elif arg.startswith("-"):
            raise ValueError("unknown runtime option " + arg)
        else:
            positional.append(arg)
            i += 1
    sizes = {"--sample-runtime": (4,), "--start-runtime": (2, 4), "--end-runtime": (2,)}
    if action is None or len(positional) not in sizes[action]:
        raise ValueError("invalid fixed-policy runtime arguments")
    return action, positional[0], positional[1], positional[2:], candidate_version


def main():
    if sys.argv[1:2] in (["--runtime-marker"], ["--verify-runtime"]):
        if len(sys.argv) != 5:
            raise ValueError("expected an audit tag, receipt directory and window or marker")
        action = runtime_marker if sys.argv[1] == "--runtime-marker" else verify_runtime
        action(*sys.argv[2:])
        return
    if sys.argv[1:] == ["--policy-sequence"]:
        print(policy_sequence())
        return
    if sys.argv[1:] == ["--policy-observation"]:
        print("{}-avd-{}".format(*policy_observation()))
        return
    if sys.argv[1:] == ["--snapshot-rocky8-dbus"]:
        print(json.dumps(dbus_identity(), sort_keys=True))
        return
    if is_runtime_invocation(sys.argv[1:]):
        action, tag, directory, pids, candidate_version = parse_runtime_cli(sys.argv[1:])
        runtime(action, tag, directory, pids, candidate_version=candidate_version)
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("start")
    parser.add_argument("end")
    parser.add_argument("--rocky8-dbus")
    parser.add_argument("--steady", action="store_true")
    parser.add_argument("--receipt")
    parser.add_argument("--lost-start", type=int, required=True)
    parser.add_argument("--lost-end", type=int, required=True)
    parser.add_argument("--candidate-version")
    parser.add_argument("--baseline-version")
    args = parser.parse_args()
    identity = None
    if args.rocky8_dbus:
        identity = dbus_identity()
        if identity != json.loads(Path(args.rocky8_dbus).read_text()):
            raise ValueError("native Rocky 8 D-Bus identity changed during the lifecycle")
    check(sys.stdin, args.start, args.end, identity, args.steady, args.lost_start, args.lost_end, args.receipt,
          candidate_version=args.candidate_version, baseline_version=args.baseline_version)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        sys.exit("Package audit: {}".format(exc))
