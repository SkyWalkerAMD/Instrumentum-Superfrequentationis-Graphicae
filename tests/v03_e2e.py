"""Exercise the shipped 0.3 Linux binaries, a private simulator, and both released clients."""
from collections import Counter
import contextlib
import grp
import hashlib
import json
import os
from pathlib import Path
import pwd
import shutil
import signal
import sys
import tempfile
import uuid

from device_cases import guard_config, sample
from gui_e2e import watchdog
from support import A, B, HERE, binaries, card, command, equal, rig, stop, suite, until, value


ROOT = HERE.parent
TERMINAL = {"completed", "cancelled", "aborted", "restore_failed"}
LEGACY = {
    "0.1.0": ("ISGCTL_V01", "8c848f5b5b42f9c238ca9fdf6c3ae34f44c46be204b07e7f529205565bb8fb33"),
    "0.2.0": ("ISGCTL_V02", "04bea90c2641495a06f2e9a50338f0bde396f0e68a01faaf0c12803ade5eee1f"),
}


def evidence(name, **observed):
    print(json.dumps(dict(observation=name, **observed), sort_keys=True), flush=True)


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def scan(s, op, *args, **kwargs):
    return s.ctl("scan", op, "--device", A, *args, **kwargs)


def finish(s, job):
    def terminal():
        status = scan(s, "status")
        equal(status["job_id"], job, "scan job binding")
        return status if status["phase"] in TERMINAL else None
    return until(terminal, "terminal scan readback", live=s.daemon, timeout=300)


def state(s):
    return card(s.observe())["scanner"]


def curve_state(scanner):
    return scanner["offsets_mhz"], scanner["lock"]


def restored(before, after):
    equal(curve_state(after), curve_state(before), "independent original offsets and lock")
    assert after["restore_writes"] > before["restore_writes"]
    assert after["restore_readbacks"] > before["restore_readbacks"]


def scanner_trial():
    with rig(start=False) as s:
        s.program(dict(event="scanner_config", model=dict(
            quantum_mhz=7, anchor_headroom_mhz=[91, 77, 63, 56])))
        s.start()
        before = state(s)
        first = scan(s, "start")
        job = first["job_id"]
        equal(scan(s, "start", rc=1)["error"]["code"], -32009, "scan exclusion")
        p = finish(s, job)
        equal((p["phase"], p["restored"], p["quantum_mhz"]), ("completed", True, 7),
              "completed real scan and measured quantum")
        after = state(s)
        restored(before, after)
        anchors = p["anchors"]
        points = p["curve"]["points"]
        equal(len(points), 256, "candidate size")
        equal([a["index"] for a in anchors], [2, 76, 150, 225], "independent anchor placement")
        quantum = p["quantum_mhz"]
        history = after["load_history"]
        backs = []
        for a in anchors:
            index = a["index"]
            rounds = [r for r in history if not r["whole_curve"] and r["index"] == index]
            assert len(rounds) >= 3 and all(r["nodes_tested"] == 1 for r in rounds)
            offsets = [int(r["curve_frequency_mhz"] - points[index]["base_mhz"]) for r in rounds]
            equal((a["voltage_mv"], offsets[0]), (points[index]["mv"], 7 * quantum),
                  "anchor voltage and initial request")
            equal([r["status"] for r in rounds[-2:]], ["stable", "computation_error"],
                  "last passing and next failed physical load")
            equal(offsets[-1] - offsets[-2], quantum, "observed adjacent bins")
            equal(a["offset_mhz"], max(0, offsets[-2] - 4 * quantum), "four-quantum backoff")
            assert all(r["actual_frequency_mhz"] < r["curve_frequency_mhz"] for r in rounds)
            backs.append([index, offsets[-2], offsets[-1], a["offset_mhz"]])
        for point in points:
            mv = point["mv"]
            if mv <= anchors[0]["voltage_mv"]:
                expected = anchors[0]["offset_mhz"]
            elif mv >= anchors[-1]["voltage_mv"]:
                expected = anchors[-1]["offset_mhz"]
            else:
                left, right = next((a, b) for a, b in zip(anchors, anchors[1:])
                                   if a["voltage_mv"] <= mv <= b["voltage_mv"])
                expected = int((left["offset_mhz"] * (right["voltage_mv"] - mv)
                                + right["offset_mhz"] * (mv - left["voltage_mv"]))
                               / (right["voltage_mv"] - left["voltage_mv"]))
            equal(point["offset_mhz"], expected, "independent voltage interpolation")
        stress = [r for r in history if r["whole_curve"]]
        assert stress and all(r["nodes_tested"] == 256 for r in stress)
        assert all(r["budget_ms"] >= 5000 for r in history)
        confidence = min(90, 100 * sum(r["status"] == "stable" for r in stress) // len(stress))
        equal(p["confidence_pct"], confidence, "independent stress confidence")
        assert after["offset_requests"] > after["load_rounds"]
        tx = "e2e-scan-trial"
        args = ["--job-id", str(job), "--transaction", tx]
        caps_before = card(s.ctl("probe-caps", "--device", A))
        trial = scan(s, "apply-result", *args)
        equal(trial["pending_confirmation"], True, "apply creates a reversible trial")
        step, = trial["steps"]
        setting = step["requested"]
        equal((setting["kind"], setting["domain"], step["readback"]),
              ("clock_offset", "graphics", setting), "verified trial write on the selected scope")
        scope = {"domain": setting["domain"], "pstate": setting["pstate"]}
        def capability(caps):
            row, = [v for v in caps["offsets"] if all(v[k] == n for k, n in scope.items())]
            return row
        equal(capability(caps_before)["write_support"], "untested", "original offset capability")
        applied = s.observe()
        assert curve_state(card(applied)["scanner"]) != curve_state(before)
        write, = applied["writes"]
        equal((write["bdf"], write["tx_id"], write["pid"], write["accepted"], write["readback"]),
              (A, tx, s.daemon.pid, True, setting), "single independently observed trial write")
        live = watchdog(s)
        equal((live["transaction"], live["remaining_ms"]), (tx, 30000), "watchdog armed")
        s.inject("advance", ms=1000)
        caps_after = card(s.ctl("probe-caps", "--device", A))
        equal(caps_after["identity"], caps_before["identity"], "same probed GPU after write")
        verified = capability(caps_after)
        equal((verified["write_support"], verified["current_mhz"]), ("verified", setting["mhz"]),
              "same domain and performance state acquired write evidence")
        # The receipt is persistent; the attached plan uses the last discovery pass.
        # Across discovery only the exact caveat resolved by that physical write may disappear.
        caveat = "Offset write has not been verified on this device and scope."
        limitations = trial["plan"]["limitations"][:]
        equal(limitations.count(caveat), 1, "initial plan describes the untested scope")
        limitations.remove(caveat)
        updated = dict(trial, plan=dict(trial["plan"], limitations=limitations))
        def after_discovery():
            retry = scan(s, "apply-result", *args)
            if retry == trial:
                return False
            equal(retry, updated, "entire receipt and plan after capability refresh")
            return True
        until(after_discovery, "retry after the verified scope reaches the planner", live=s.daemon)
        repeated = s.observe()
        equal(len(repeated["writes"]), len(applied["writes"]), "retry after refresh makes no new write")
        equal(value(card(repeated)["settings"], "clock_offset", **scope), setting, "physical offset after retry")
        current = watchdog(s)
        equal((current["transaction"], current["deadline_mono_ns"], current["remaining_ms"]),
              (tx, live["deadline_mono_ns"], 29000), "retry preserves the original watchdog deadline")
        s.inject("advance", ms=current["remaining_ms"] - 1)
        equal(watchdog(s)["transaction"], tx, "candidate still present before deadline")
        s.inject("advance", ms=1)
        equal(watchdog(s)["transaction"], None, "deadline withdrew trial")
        equal(curve_state(state(s)), curve_state(before), "watchdog restored physical table and lock")
        evidence("scanner_trial", quantum_mhz=quantum, anchors_index_pass_fail_result=backs,
                 load_rounds=len(history), stress_rounds=len(stress), candidate_points=len(points),
                 confidence_pct=confidence, watchdog_ms=live["remaining_ms"], retry_remaining_ms=current["remaining_ms"],
                 scope=scope, write_support=[capability(caps_before)["write_support"], verified["write_support"]],
                 independent_offset_mhz=setting["mhz"], writes_after_retry=len(repeated["writes"]))


def first_candidate_unstable():
    with rig(start=False) as s:
        s.program(dict(event="scanner_config", model=dict(
            quantum_mhz=7, anchor_headroom_mhz=[28, 21, 35, 14])))
        s.start()
        before = state(s)
        p = finish(s, scan(s, "start")["job_id"])
        equal(p["phase"], "completed", "scan survives initial computation errors")
        observed = state(s)
        restored(before, observed)
        equal(len(p["anchors"]), 4, "all four retries completed")
        for anchor in p["anchors"]:
            i = anchor["index"]
            base = p["curve"]["points"][i]["base_mhz"]
            rounds = [r for r in observed["load_history"] if r["index"] == i and not r["whole_curve"]]
            equal([(r["curve_frequency_mhz"] - base, r["status"]) for r in rounds],
                  [(49, "computation_error"), (0, "stable")], "first candidate and zero retry")
            equal(anchor["offset_mhz"], 0, "zero fallback")
        evidence("initial_candidate_fallback", quantum_mhz=p["quantum_mhz"], zero_retries=4)


def custom_baseline(s):
    offsets = [(i % 19) - 9 for i in range(256)]
    lock = dict(kind="node", index=13)
    s.program(dict(event="scanner_baseline", offsets_mhz=offsets, lock=lock))
    before = state(s)
    equal(curve_state(before), (offsets, lock), "seed nonuniform original table")
    return before


def scanner_cancel():
    with rig() as s:
        before = custom_baseline(s)
        job = scan(s, "start")["job_id"]
        until(lambda: curve_state(state(s)) != curve_state(before), "observable scan changes")
        wrong = scan(s, "cancel", "--job-id", str(job ^ 1 or 2), rc=1)
        equal(wrong["error"]["code"], -32009, "cancel checks job identity")
        request = scan(s, "cancel", "--job-id", str(job))
        equal(request["phase"], "restoring", "cancellation acknowledgement")
        end = finish(s, job)
        equal((end["phase"], end["restored"], end["curve"]), ("cancelled", True, None),
              "cancelled only after readback")
        restored(before, state(s))


def safeguard_record_replay():
    with rig(start=False) as s:
        s.program(dict(event="inject", fault=dict(kind="power_bounds", min_mw=200000,
                                                  default_mw=240000, max_mw=350000)))
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[6000] * 6))
        s.start()
        before = custom_baseline(s)
        guard_config(s)
        recording = s.ctl("record", "start", "--max-duration-secs", "300", "--max-bytes", "2097152")
        equal(s.ctl("record", "status")["recording_id"], recording["recording_id"], "recording identity")
        s.inject("advance", ms=1)
        job = scan(s, "start")["job_id"]
        until(lambda: curve_state(state(s)) != curve_state(before), "scan in progress before alarm")
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[5999, 10000] + [8000] * 4))
        s.inject("advance", ms=0)
        immediately = s.observe()
        equal(card(immediately)["power_limit_mw"], 200000, "verified emergency power cap")
        p = finish(s, job)
        equal([p["phase"], p["reason"], p["restored"], p["curve"]],
              ["aborted", "safeguard", True, None], "Safeguard+ interrupted scan")
        restored(before, state(s))
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[6000] * 6))
        s.inject("advance", ms=1)
        equal(scan(s, "start", rc=1)["error"]["code"], -32009, "clamp prevents a new scan")
        equal(scan(s, "apply-result", "--job-id", str(job), "--transaction", "bad-scan",
                   rc=1)["error"]["code"], -32009, "aborted scan cannot be applied")
        equal(s.apply("above-ceiling", "--power-mw", "240000", rc=1)["error"]["code"],
              -32009, "protection survives clearing the fault")
        observed = s.observe()
        equal((card(observed)["power_limit_mw"], card(observed, B)["power_limit_mw"]),
              (200000, 280000), "ceiling persists only on the bound GPU")
        writes = [w for w in observed["writes"] if w["setting"]["kind"] == "power_limit"]
        equal([(w["tx_id"], w["setting"]["mw"], w["readback"]["mw"]) for w in writes],
              [("safeguard", 200000, 200000)], "only the emergency power write")
        path = s.base / "recording.jsonl"
        receipt = s.ctl("record", "stop", "--output", path)
        clone = s.base / "download.jsonl"
        download = s.ctl("record", "download", "--recording-id", str(recording["recording_id"]),
                         "--output", clone)
        equal((receipt["active"], receipt["bytes"], download["bytes"], clone.read_bytes()),
              (False, path.stat().st_size, path.stat().st_size, path.read_bytes()),
              "stopped recording and paged download")
        assert 8192 < receipt["bytes"] <= 2097152
        stop(s.daemon)
        stop(s.sim)
        equal(s.daemon.returncode, 0, "controller completed shutdown before replay")
        assert s.sim.returncode in (0, -signal.SIGTERM)
        lines = [json.loads(v) for v in path.read_text().splitlines()]
        counts = Counter(e["kind"] for e in lines)
        assert all(e["version"] == 1 for e in lines) and counts["frame"] > 0
        assert any(e["kind"] == "safeguard" and e["ceiling_mw"] == 200000 for e in lines)
        assert any(e["kind"] == "scanner" and e["progress"]["phase"] == "aborted"
                   and e["progress"]["restored"] for e in lines)
        replay = s.ctl("record", "replay", path)
        equal(replay["entries"], lines, "offline timeline retains every original event")
        equal(replay["entry_count"], len(lines), "offline entry count")
        frame = next(e for e in reversed(lines) if e["kind"] == "frame")
        pos = frame["at_mono_ns"] - lines[0]["at_mono_ns"]
        selection = s.ctl("record", "replay", path, "--position-ns", str(pos))
        same_time = [e for e in lines if e["at_mono_ns"] == frame["at_mono_ns"]]
        equal(selection["event"], same_time[-1], "offline seek and ordered timestamp ties")
        equal(selection["control"], dict(position_ns=pos, paused=True), "paused relative cursor")
        replayed = selection["frame"]
        equal(replayed["frame_seq"], frame["frame_seq"], "matching offline frame")
        for source, saved in zip(replayed["samples"], frame["samples"]):
            for k in ("provider", "sample_seq", "collected_at_mono_ns", "stale"):
                equal(source[k], saved[k], "offline acquisition " + k)
        equal(len(replayed["samples"]), len(frame["samples"]), "all captured streams")
        assert replayed["samples"]
        evidence("safeguard_recording", ceiling_mw=card(observed)["power_limit_mw"],
                 original_curve_nodes=len(before["offsets_mhz"]), bytes=receipt["bytes"],
                 events=dict(counts), offline_frame_samples=len(replayed["samples"]))


def recording_limits():
    with rig() as s:
        limit = 65536
        start = s.ctl("record", "start", "--max-duration-secs", "3", "--max-bytes", str(limit))
        def stopped():
            s.inject("advance", ms=100)
            current = s.ctl("record", "status")
            return current if not current["active"] else None
        finished = until(stopped, "automatic recording deadline", timeout=30)
        equal(finished["recording_id"], start["recording_id"], "deadline stops the original recording")
        path = s.base / "bounded.jsonl"
        s.ctl("record", "download", "--recording-id", str(start["recording_id"]), "--output", path)
        content = path.read_bytes()
        equal(len(content), finished["bytes"], "bounded file length")
        assert 0 < len(content) <= limit and content.endswith(b"\n")
        entries = [json.loads(line) for line in content.splitlines()]
        assert all(e["version"] == 1 for e in entries)
        assert finished["dropped"] > 0 and any(e["kind"] == "gap" and e["dropped"] > 0 for e in entries)
        evidence("bounded_recording", limit=limit, bytes=len(content), dropped=finished["dropped"],
                 complete_lines=len(entries))


HID_PINS = {
    "normal": [6500, 7000, 8000, 9500, 11000, 12000],
    "single-pin-overcurrent": [12001, 10000, 10000, 10000, 10000, 10000],
    "six-pin-imbalance": [4000, 5400, 6300, 7300, 8300, 9501],
    "disconnect": [6500, 7000, 8000, 9500, 11000, 12000],
}


def offline_hid(name):
    tools = binaries()
    with tempfile.TemporaryDirectory(prefix="isg-hid-") as tmp:
        path = Path(tmp) / "input.jsonl"
        command([tools["isg-sim"], "hid-replay", "--scenario", name, "--output", path])
        fixture = ROOT / "crates" / "isg-sim" / "fixtures" / "hid" / (name + ".jsonl")
        equal([json.loads(v) for v in path.read_text().splitlines()],
              [json.loads(v) for v in fixture.read_text().splitlines()], "golden input reports")
        report = json.loads(command([tools["isgctl"], "--socket", Path(tmp) / "absent.sock", "--json",
                                     "plugin", "verify-hid-replay", path]))
        equal((report["version"], report["synthetic"]), (1, True), "offline synthetic provenance")
        events = report["events"]
        lost = name == "disconnect"
        equal(len(events), 6 if lost else 5, "decoded event count")
        end = events[-1]
        equal(end["connected"], not lost, "HID physical connection state")
        first, second = end["connectors"]
        pins = HID_PINS[name]
        alarm = max(pins) > 12000 or max(pins) - min(pins) > 5500
        equal((first["currents_ma"], first["software_alarm"], first["firmware_alarm"]),
              (pins, alarm, False), "six actual decoded currents and separate alarm sources")
        equal((second["currents_ma"], second["software_alarm"], second["firmware_alarm"]),
              ([4000] * 6, False, False), "other connector unchanged")
        for c in (first, second):
            equal((c["currents_stale"], c["firmware_stale"]), (lost, lost), "disconnect freshness")
        equal((first["current_at_mono_ns"], second["current_at_mono_ns"]), (100000000, 0),
              "original acquisition times")
        if lost:
            previous = events[-2]["connectors"]
            equal([(x["current_seq"], x["current_at_mono_ns"]) for x in end["connectors"]],
                  [(x["current_seq"], x["current_at_mono_ns"]) for x in previous],
                  "disconnection does not refresh last samples")
        evidence("offline_hid", scenario=name, events=len(events), software_alarm=alarm,
                 connected=end["connected"], pins_ma=pins)


@contextlib.contextmanager
def managed_provider(s):
    # Use the documented service restrictions. Every temporary name is unique, so the
    # installed daemon, unit, sample provider and existing accounts can keep running.
    provider = "e2e" + uuid.uuid4().hex[:10]
    account = "isg-" + provider
    unit = "isg-plugin-" + provider + ".service"
    fragment = Path("/etc/systemd/system") / unit
    # Keep the fixture executable in a root-controlled path outside systemd's implicit mounts.
    with tempfile.TemporaryDirectory(prefix="isg-plugin-e2e-", dir="/usr/lib") as temp, \
            contextlib.ExitStack() as cleanup:
        root = Path(temp)
        command(["groupadd", "--system", account])
        def remove_group():
            try:
                grp.getgrnam(account)
            except KeyError:
                return
            command(["groupdel", account])
        cleanup.callback(remove_group)
        mail = [m for m in {Path("/var/mail", account).resolve(), Path("/var/spool/mail", account).resolve()}
                if not m.exists() and not m.is_symlink()]
        command(["useradd", "--system", "--no-create-home", "--no-user-group", "--no-log-init",
                 "--gid", account, "--shell", "/usr/sbin/nologin", account])
        cleanup.callback(command, ["userdel", account])
        identity = pwd.getpwnam(account)
        def remove_empty_mail():
            for path in mail:
                if path.is_file() and not path.is_symlink():
                    info = path.stat()
                    if info.st_uid == identity.pw_uid and info.st_size == 0:
                        path.unlink()
        cleanup.callback(remove_empty_mail)
        root.chmod(0o755)
        image = root / "isgctl"
        shutil.copyfile(s.bin["isgctl"], str(image))
        image.chmod(0o755)
        equal(digest(image), digest(s.bin["isgctl"]), "release bridge executable")
        capture = root / "input.jsonl"
        command([s.bin["isg-sim"], "hid-replay", "--scenario", "disconnect", "--output", capture])
        os.chown(str(capture), 0, identity.pw_gid)
        capture.chmod(0o640)
        sources = []
        for connector in ("c1", "c2"):
            channels = [(connector + ".pin" + str(i), "current", "A", 65.535) for i in range(1, 7)]
            channels.extend((connector, kind, "bool", 1) for kind in ("software_alarm", "firmware_alarm"))
            for channel, metric, unit_name, maximum in channels:
                sources.append(dict(id=channel + "." + metric, device="lab-psu", channel=channel,
                                    metric=metric, unit=unit_name, min_period_ms=100, ttl_ms=1000,
                                    min_value=0, max_value=maximum))
        manifest = root / "manifest.json"
        manifest.write_text(json.dumps(dict(executable=str(image), gid=identity.pw_gid, protocol_version=2,
                                            auto_start=False, binding=dict(provider=provider, uid=identity.pw_uid,
                                                                           roles=["telemetry"], sources=sources))))
        examples = ROOT / "docs" / "examples"
        unit_text = (examples / "isg-plugin-labpsu.service").read_text()
        unit_text = unit_text.replace("/run/isg/plugin-labpsu/provider.sock",
                                      str(s.base / ("plugin-" + provider) / "provider.sock"))
        unit_text = unit_text.replace("/etc/isg/plugin-input/labpsu/normal.jsonl", str(capture))
        unit_text = unit_text.replace("/usr/libexec/isg/plugins/isgctl", str(image))
        unit_text = unit_text.replace("isg-labpsu", account).replace("--provider labpsu", "--provider " + provider)
        with fragment.open("x") as f:
            f.write(unit_text)
        cleanup.callback(command, ["systemctl", "daemon-reload"])
        cleanup.callback(fragment.unlink)
        command(["systemctl", "daemon-reload"])
        cleanup.callback(command, ["systemctl", "stop", unit])
        s.start("--plugin-manifest", str(manifest))
        cleanup.callback(stop, s.daemon)
        try:
            yield provider, unit, identity, image
        except Exception:
            print(command(["journalctl", "-b", "-u", unit, "--no-pager", "-n", "30"]), file=sys.stderr)
            raise


def plugin_disconnect():
    with rig(start=False) as s, managed_provider(s) as (provider, unit, identity, image):
        initial, = s.ctl("plugin", "list")
        equal((initial["provider"], initial["protocol_version"], initial["online"], initial["stale"]),
              (provider, 2, False, True), "manifest requires explicit activation")
        equal(s.ctl("plugin", "register", "--provider", "unknown-provider", rc=1)["error"]["code"],
              -32003, "unapproved provider denied")
        s.ctl("plugin", "register", "--provider", provider)
        def known(online):
            h = s.ctl("plugin", "status", "--provider", provider)
            return h if h["online"] == online and h["source_count"] == 16 and h["last_poll_mono_ns"] is not None else None
        health = until(lambda: known(True), "managed v2 poll from all bound sources", live=s.daemon, timeout=60)
        equal(health["stale"], True, "synthetic source does not acquire a host timestamp")
        pid = int(command(["systemctl", "show", "-p", "MainPID", "--value", unit]))
        proc = Path("/proc") / str(pid)
        assert pid > 1 and os.path.samefile(str(proc / "exe"), str(image))
        fields = dict(line.split(":", 1) for line in (proc / "status").read_text().splitlines())
        equal([int(v) for v in fields["Uid"].split()], [identity.pw_uid] * 4, "kernel provider UIDs")
        equal([int(v) for v in fields["Gid"].split()], [identity.pw_gid] * 4, "kernel provider GIDs")
        equal((int(fields["CapEff"], 16), int(fields["NoNewPrivs"])), (0, 1), "provider confinement")
        def streams():
            rows = s.ctl("status")["telemetry"]["samples"]
            return [x for x in rows if x["provider"] == provider]
        rows = streams()
        equal(len(rows), 16, "all managed v2 streams")
        assert all(x["stale"] and x["collected_at_mono_ns"] is None for x in rows)
        epoch, = {x["provider_epoch"] for x in rows}
        command(["systemctl", "stop", unit])
        closed = until(lambda: known(False), "detected real provider process exit", live=s.daemon)
        assert closed["stale"] and not proc.exists()
        # The simulator's own timed acquisition remains independent of the provider process.
        s.inject("temperature", c=53)
        native = sample(s.status()["telemetry"], "gpu.gpu_temperature", "sim.nvml")
        equal((native["value"], native["stale"]), (53, False), "healthy GPU source during provider outage")
        new_rows = streams()
        equal([(x["channel_id"], x["metric"], x["collected_at_mono_ns"], x["stale"]) for x in new_rows],
              [(x["channel_id"], x["metric"], x["collected_at_mono_ns"], True) for x in rows],
              "provider outage cannot refresh source timestamps")
        def reconnected():
            if not known(True):
                return None
            current = streams()
            return current if len(current) == 16 and all(x["provider_epoch"] != epoch for x in current) else None
        until(reconnected, "new authenticated provider epoch and catalog", live=s.daemon, timeout=30)
        equal(s.observe()["writes"], [], "monitoring and reconnect leave equipment untouched")
        evidence("managed_plugin", protocol=2, sources=len(rows), effective_capabilities=0,
                 kernel_uid_verified=True, kernel_gid_verified=True, fresh_gpu_c=53, new_session=True)


def timed_hid_disconnect():
    records = [json.loads(v) for v in (ROOT / "crates/isg-sim/fixtures/hid/disconnect.jsonl").read_text().splitlines()]
    with rig(start=False) as s:
        for event in records[:-1]:
            s.program(dict(event="at", at_ms=event["at_mono_ns"] // 1000000))
            s.program(dict(event="passive_hid", record=event))
        s.start()
        s.inject("advance", ms=0)
        before = sample(s.status()["telemetry"], "c0.pin1.current")
        equal((before["value"], before["collected_at_mono_ns"], before["stale"]),
              (6.5, 100000000, False), "fresh source-clock passive acquisition")
        event = records[-1]
        s.program(dict(event="at", at_ms=event["at_mono_ns"] // 1000000))
        s.program(dict(event="passive_hid", record=event))
        s.inject("advance", ms=0)
        s.inject("temperature", c=52)
        frame = s.status()["telemetry"]
        lost = sample(frame, "c0.pin1.current")
        equal((lost["stale"], lost["collected_at_mono_ns"], lost["sample_seq"]),
              (True, before["collected_at_mono_ns"], before["sample_seq"]),
              "lost input retains original acquisition")
        gpu = sample(frame, "gpu.gpu_temperature", "sim.nvml")
        equal((gpu["stale"], gpu["value"]), (False, 52), "other provider stays live")
        evidence("timed_hid_disconnect", last_collection_ns=lost["collected_at_mono_ns"],
                 stale=lost["stale"], other_provider_stale=gpu["stale"])


def acceptance():
    steps = ["connection", "probe_caps", "baseline", "trial_write_readback",
             "watchdog_rollback", "external_fan_ownership"]
    reasons = ["mode_verified", "device_identity_verified", "baseline_read", "changed_value_read_back",
               "deadline_and_baseline_verified", "external_target_preserved"]
    with rig() as s:
        before = s.observe()
        mismatch = s.ctl("accept", "--hardware", rc=1)
        equal((mismatch["mode"], mismatch["passed"]), ("hardware", False), "mode mismatch fails closed")
        equal([(v["outcome"], v["reason"]) for v in mismatch["steps"]],
              [("failed", "mode_mismatch")] + [("skipped", "prerequisite_unmet")] * 5,
              "hardware mode against simulator")
        equal(s.observe()["writes"], before["writes"], "hardware mismatch made zero writes")
        report = s.ctl("accept", "--sim", "--reversible-trial-secs", "15", timeout=90)
        expected_steps = [dict(step=name, reason=why, outcome="passed") for name, why in zip(steps, reasons)]
        equal(report, dict(version=1, mode="sim", reversible_trial_secs=15, passed=True, steps=expected_steps),
              "six fully redacted acceptance steps")
        after = s.observe()
        equal(card(after)["power_limit_mw"], card(before)["power_limit_mw"], "independent trial rollback")
        assert any(w["accepted"] and w["changed"] and w["readback"] is not None for w in after["writes"])
        evidence("acceptance", steps=report["steps"], hardware_mismatch_writes=0)


def old_client(version):
    name, expected_digest = LEGACY[version]
    image = Path(os.environ[name])
    equal(digest(image), expected_digest, "official Ubuntu " + version + " client ELF")
    with rig() as s:
        def old(*args):
            return json.loads(command([image, "--socket", s.socket, "--json"] + list(args)))
        equal(command([image, "--version"]).split()[-1], version, "released client version")
        caps = old("probe-caps")
        equal(caps["mode"], "sim", "legacy capability reply")
        equal(len(caps["devices"]), 2, "old client sees both devices")
        device = ["--device", A]
        before = card(s.observe())["power_limit_mw"]
        equal(card(old("status", *device))["identity"]["bdf"], A, "legacy device status")
        old("fan", "status", *device)
        old("safeguard", "status", *device)
        if version == "0.2.0":
            equal(old("whoami")["sim_mode"], True, "0.2 identity schema")
        args = ["apply", "--transaction", "previous-client", "--power-mw", "200000"] + device
        trial = old(*args)
        equal(trial["pending_confirmation"], True, "legacy reversible write")
        written = s.observe()
        equal(card(written)["power_limit_mw"], 200000, "independently observed legacy write")
        equal(old(*args), trial, "old client idempotent retry")
        equal(len(s.observe()["writes"]), len(written["writes"]), "legacy retry makes no second write")
        reset = old("reset", *device)
        equal(reset["outcome"], "restored", "legacy reset outcome")
        equal(card(s.observe())["power_limit_mw"], before, "independently observed legacy restoration")
        evidence("previous_client", version=version, elf_sha256=expected_digest,
                 power_mw=[before, 200000, before])


if __name__ == "__main__":
    if os.geteuid() != 0:
        sys.exit("Run as root to exercise the managed v2 provider and control transactions.")
    cases = [("scanner-four-anchors-and-watchdog", scanner_trial),
             ("scanner-initial-failure-zero-retry", first_candidate_unstable),
             ("scanner-cancel-custom-baseline", scanner_cancel),
             ("safeguard-interrupt-and-offline-replay", safeguard_record_replay),
             ("bounded-recording", recording_limits),
             ("managed-v2-provider-disconnect", plugin_disconnect),
             ("timed-hid-disconnect-isolation", timed_hid_disconnect)]
    cases.extend(("offline-hid-" + n, lambda n=n: offline_hid(n)) for n in HID_PINS)
    cases.append(("accept-sim-and-hardware-mismatch", acceptance))
    cases.extend(("official-client-" + v, lambda v=v: old_client(v)) for v in LEGACY)
    evidence("inputs", test_sha256=digest(__file__), support_sha256=digest(HERE / "support.py"),
             binaries={n: digest(image) for n, image in binaries().items()})
    sys.exit(suite("v0.3-release-e2e", cases))
