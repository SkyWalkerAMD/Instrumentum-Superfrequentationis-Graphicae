import json
from pathlib import Path
import tempfile

from support import A, B, binaries, card, command, equal, rig, scenarios, stop, value


def sample(frame, stream, provider="sim.hid-psu"):
    channel, metric = stream.rsplit(".", 1)
    return next(v for v in frame["samples"] if (v["channel_id"], v["metric"], v["provider"]) ==
                (channel, metric, provider))


def mixed_status():
    case = scenarios()["sim-mixed-status"]
    with rig(start=False) as s:
        # Seed the scripted reports before the daemon's first read of the fixture.
        # This makes seq=1 the first trusted capture even on a heavily loaded guest.
        rows = []
        clock = 0
        for e in case["input"]["events"]:
            if s.daemon is None and e["at_ms"] > 0:
                s.start()
            if clock != e["at_ms"]:
                clock = e["at_ms"]
                s.program(dict(event="at", at_ms=clock))
            channel, metric = e["stream"].split(".", 1)
            if e["event"] == "capture":
                field = {"currents_ma": [int(v * 1000) for v in e["value"]]} if metric == "currents" else {
                    "alarm": bool(e["value"])}
                s.program(dict(event="hid_capture", connector=channel, **field))
            elif e["event"] == "fail":
                s.program(dict(event="hid_fail", connector=channel, stream=metric, status=e["status"]))
            else:
                # Advance(0) acknowledges a completed sampling pass without changing input time.
                s.inject("advance", ms=0)
                frame = s.ctl("watch", "--device", A, "--count", "1", "--interval-ms", "100")
                reading = sample(frame, e["stream"])
                equal([reading["ttl_ns"], reading["time_basis"], reading["bus_epoch"], reading["device_id"]],
                      [case["input"]["ttl_ms"] * 1000000, "source_sample", frame["bus_epoch"], "SIM-PSU-A"],
                      "HID provenance")
                rows.append([frame["published_at_mono_ns"] // 1000000, e["stream"], reading["value"],
                             reading["collected_at_mono_ns"], reading["sample_seq"],
                             reading["last_status"], reading["stale"]])
        equal({"rows": rows}, case["expected"], "all Chapter 14 mixed-status rows")


def scanner():
    case = scenarios()["sim-scanner-four-anchors"]
    binary = binaries()["isg-sim"]
    with tempfile.TemporaryDirectory() as base:
        path = Path(base) / "input.json"
        def run(data):
            path.write_text(json.dumps(data), encoding="utf-8")
            return json.loads(command([binary, "scanner", "--input", path]))
        got = run(dict(mode="library_model", device="gpu-a", input=case["input"]))
        equal({k: got[k] for k in case["expected"]}, case["expected"], "all Chapter 14 scanner fields")
        for success, expected in ((8, 80), (9, 90), (10, 90)):
            got = run(dict(mode="stress", rounds=[True] * success + [False] * (10 - success)))
            equal(got["percent"], expected, "stress display")
        got = run(dict(mode="driver_blackbox", events=[
            dict(event="start", accepted=True), dict(event="callback", registered=False),
            dict(event="progress", percent=44), dict(event="cancel", accepted=True),
            dict(event="complete", status="cancelled", summary={"synthetic": 1})]))
        equal(got, dict(active=False, status="cancelled", progress=[44], driver_summary={"synthetic": 1},
                        events=["started", "callback_failed", "cancel_acknowledged", "finished"]),
              "driver-supplied completion and no fitted nodes")


def guard_config(s, bdf=A, source="software", hold=0, ttl=200):
    return s.ctl("safeguard", "configure", "--device", bdf, "--connector", "c0",
                 "--source", source, "--pin-limit-ma", "11000", "--spread-limit-ma", "4000",
                 "--hold-ms", str(hold), "--recovery-ms", "0", "--ttl-ms", str(ttl))


def safeguard(minimum, baseline, expected):
    with rig(start=False) as s:
        s.program(dict(event="inject", fault=dict(kind="power_bounds", min_mw=minimum,
                                                   default_mw=240000, max_mw=300000)))
        if baseline != 240000:
            s.program(dict(event="inject", fault=dict(kind="external_write",
                                                      setting=dict(kind="power_limit", mw=baseline))))
        # Both equalities are safe, then 5999 mA makes the spread 4001 mA.
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[6000, 10000, 8000, 8000, 8000, 8000]))
        s.start()
        s.inject("reorder_devices")
        guard_config(s)
        first = s.observe()
        equal(card(first)["power_limit_mw"], baseline, "baseline and strict threshold")
        equal([w for w in first["writes"] if w["role"] != "external"], [], "no threshold-equality writes")
        s.program(dict(event="at", at_ms=10))
        s.program(dict(event="hid_capture", connector="c1", currents_ma=[14000] * 6, alarm=True))
        s.inject("advance", ms=0)
        equal(s.observe()["writes"], first["writes"], "unbound PSU connector cannot act")
        s.program(dict(event="at", at_ms=20))
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[5999, 10000, 8000, 8000, 8000, 8000]))
        s.inject("advance", ms=0)
        status = s.status()
        equal(value(card(status)["settings"], "power_limit")["mw"], expected, "configured cap through CLI")
        samples = [sample(status["telemetry"], "c0.pin{}.current".format(i)) for i in range(1, 7)]
        equal([(v["value"], v["collected_at_mono_ns"], v["unit"], v["stale"]) for v in samples],
              [(v, 20000000, "A", False) for v in [5.999, 10, 8, 8, 8, 8]], "six fresh pins")
        observed = s.observe()
        equal([card(observed)["power_limit_mw"], card(observed, B)["power_limit_mw"]], [expected, 280000],
              "bound card only after enumeration reorder")
        writes = observed["writes"][len(first["writes"]):]
        equal([(w["bdf"], w["tx_id"], w["setting"]["mw"], w["readback"]["mw"]) for w in writes],
              [(A, "safeguard", expected, expected)] if baseline != expected else [], "verified action count")
        s.program(dict(event="at", at_ms=21))
        s.program(dict(event="hid_capture", connector="c0", currents_ma=[6000] * 6, alarm=False))
        s.inject("advance", ms=0)
        after = s.observe()
        equal([card(after)["power_limit_mw"], len(after["writes"])], [expected, len(observed["writes"])],
              "no power increase after clear")


def watchdog(kind):
    with rig() as s:
        tx = "guard-" + kind
        limit = "200000"
        if kind == "temperature":
            s.inject("temperature", c=88)
            s.inject("advance", ms=200)
        s.apply(tx, "--timeout-s", "30", "--power-mw", limit)
        if kind == "xid":
            s.inject("xid", code=42)
        elif kind == "temperature":
            old = s.status()
            stale = sample(old["telemetry"], "gpu.gpu_temperature", "sim.nvml")
            equal([card(old)["pending_transaction"], stale["value"], stale["stale"]],
                  [tx, 88, True], "expired 88 C sample cannot withdraw a new trial")
            s.inject("temperature", c=87)
        else:
            s.inject("advance", ms=29999)
        current = s.status()
        equal(card(current)["pending_transaction"], tx, "trial survives prior boundary")
        equal(card(s.observe())["power_limit_mw"], int(limit), "candidate before withdrawal")
        if kind == "xid":
            s.inject("xid", code=79)
        elif kind == "temperature":
            s.inject("temperature", c=88)
        else:
            s.inject("advance", ms=1)
        current = s.status()
        equal([card(current)["pending_transaction"], value(card(current)["settings"], "power_limit")["mw"]],
              [None, 240000], "withdrawn candidate via CLI")
        observed = s.observe()
        equal([(w["tx_id"], w["setting"]["mw"], w["readback"]["mw"]) for w in observed["writes"]],
              [(tx, 200000, 200000), (tx + ":recovery", 240000, 240000)], "exactly one rollback")
        equal(card(observed)["online"], True, "device accessible after fault")
        denied = s.ctl("confirm", "--device", A, "--transaction", tx, rc=1)
        equal(denied["error"]["code"], -32011 if kind == "timeout" else -32009, "withdrawn confirmation code")
        s.inject("advance", ms=0)
        equal(s.observe()["writes"], observed["writes"], "no repeated compensating writes")


def external_fan():
    with rig() as s:
        ext = {"kind": "fan", "index": 1, "percent": 77}
        s.program(dict(event="inject", fault=dict(kind="external_write", setting=ext)))
        denied = s.ctl("fan", "manual", "--index", "1", "--percent", "77", "--device", A, rc=1)
        equal(denied["error"]["code"], -32009, "pre-existing same target remains external")
        s.ctl("fan", "manual", "--index", "0", "--percent", "50", "--device", A)
        s.apply("layered-fan", "--fan", "0=60")
        stop(s.daemon, kill=True)
        first = s.observe()
        equal([v["percent"] for v in card(first)["fans"]], [60, 77], "independent fan states after kill")
        s.recover()
        after = s.observe()
        restores = after["writes"][len(first["writes"]):]
        equal([(w["role"], w["setting"]["index"], w["setting"]["percent"], w["readback"]) for w in restores],
              [("recover-fans", 0, p, {"kind": "fan", "index": 0, "percent": p}) for p in (50, None)],
              "restore previous owned target, then device automatic")
        equal([v["percent"] for v in card(after)["fans"]], [None, 77], "external fan preserved")
        s.recover()
        equal(s.observe()["writes"], after["writes"], "no second cleanup writes")


def external_repeated_value():
    with rig() as s:
        s.ctl("fan", "manual", "--device", A, "--index", "0", "--percent", "50")
        prior = s.ctl("fan", "status", "--device", A)
        s.program(dict(event="inject", fault=dict(kind="external_write", setting=dict(
            kind="fan", index=0, percent=50))))
        new = s.ctl("fan", "status", "--device", A)
        equal(new, prior, "headless controller cannot distinguish same-value external write")
        observed = s.observe()
        equal([(w["role"], w["changed"], w["accepted"]) for w in observed["writes"]],
              [("isgd", True, True), ("external", False, True)], "observer alone distinguishes second writer")
        stop(s.daemon, kill=True)
        s.recover()
        equal(card(s.observe())["fans"][0]["mode"], "auto", "durable original owner's automatic handoff")


def operator_reset():
    with rig() as s:
        s.apply("operator-reset", "--power-mw", "200000")
        s.inject("advance", ms=100)
        status = s.status()
        equal([card(status)["pending_transaction"], value(card(status)["settings"], "power_limit")["mw"]],
              ["operator-reset", 200000], "healthy headless trial before operator report")
        readings = status["telemetry"]["samples"]
        equal(any("black_screen" in r["metric"] or "display_black" in r["metric"] for r in readings), False,
              "no synthetic black-screen detector")
        report = s.ctl("reset", "--device", A)
        equal([report["transaction"], report["outcome"], report["restored"], report["steps"][0]["readback"]["mw"]],
              ["operator-reset", "restored", 1, 240000], "operator-initiated recovery from a second CLI")
        equal(card(s.observe())["power_limit_mw"], 240000, "independent readback after manual reset")


def startup():
    with rig() as s:
        identity = card(s.status())["identity"]
        profile = dict(version=2, name="verified", uuid=identity["uuid"], bdf=A,
                       settings=[dict(kind="power_limit", mw=200000)])
        equal(s.ctl("profile", "save", "--profile", json.dumps(profile)), profile, "persist profile")
        s.ctl("profile", "set-startup", "--device", A, "--name", profile["name"])
        stop(s.daemon)
        s.start()
        equal(s.observe()["writes"], [], "unconfirmed startup has zero hardware writes")
        report = s.ctl("profile", "apply", "--device", A, "--name", profile["name"], "--transaction", "accepted")
        equal(report["pending_confirmation"], True, "explicit profile trial")
        reply = s.ctl("confirm", "--device", A, "--transaction", "accepted")
        equal(s.ctl("confirm", "--device", A, "--transaction", "accepted"), reply, "duplicate confirmation")
        stop(s.daemon)
        previous = s.observe()["writes"]
        s.start()
        same = card(s.status())
        equal([same["pending_transaction"], s.observe()["writes"]], [None, previous], "same baseline startup skipped")
        stop(s.daemon)
        s.program(dict(event="inject", fault=dict(kind="external_write", setting=dict(kind="power_limit", mw=240000))))
        s.start()
        current = card(s.status())
        tx = current["pending_transaction"]
        if not tx or not tx.startswith("startup-"):
            raise AssertionError("expected a distinct reversible startup trial, got {!r}".format(tx))
        equal(value(current["settings"], "power_limit")["mw"], 200000, "confirmed startup candidate")
        s.inject("advance", ms=30000)
        current = card(s.status())
        equal([current["pending_transaction"], value(current["settings"], "power_limit")["mw"]],
              [None, 240000], "unconfirmed reboot replay returns to verified fallback")
        stop(s.daemon)
        before = s.observe()["writes"]
        s.start()
        equal(s.observe()["writes"], before, "disabled startup candidate stays disabled")


def dual_transactions():
    with rig() as s:
        s.inject("commit_drop_ack", field={"kind": "power_limit"})
        trial = s.apply("uncertain", "--power-mw", "200000")
        equal([trial["outcome"], trial["steps"][0]["readback"]["mw"]], ["applied", 200000],
              "device readback resolves lost acknowledgement")
        equal(s.apply("uncertain", "--power-mw", "200000"), trial, "retry returns the same receipt")
        tx_b = s.apply("second-card", "--power-mw", "230000", bdf=B)
        equal(tx_b["bdf"], B, "second simultaneous card trial")
        status = s.ctl("status")
        equal([card(status, gpu)["pending_transaction"] for gpu in (A, B)], ["uncertain", "second-card"],
              "independent per-card pending journals")
        s.inject("xid", bdf=B, code=79)
        s.inject("advance", ms=29999)
        equal(s.ctl("confirm", "--device", A, "--transaction", "uncertain")["confirmed"], True,
              "timely confirmation one millisecond before deadline")
        s.inject("advance", ms=1)
        equal(s.ctl("confirm", "--device", A, "--transaction", "uncertain")["confirmed"], True,
              "confirmed receipt remains idempotent after expiry")
        snap = s.observe()
        equal([card(snap, gpu)["power_limit_mw"] for gpu in (A, B)], [200000, 280000], "separate card outcomes")
        equal([(w["bdf"], w["tx_id"], w["setting"]["mw"]) for w in snap["writes"]],
              [(A, "uncertain", 200000), (B, "second-card", 230000), (B, "second-card:recovery", 280000)],
              "no duplicate submission after lost acknowledgement")
        first = snap["writes"][0]
        equal([first["accepted"], first["changed"], first["readback"]["mw"]], [True, True, 200000],
              "observer separates committed write from lost acknowledgement")
        if first["status"] == "ok":
            raise AssertionError("injected lost acknowledgement was not observed")


def modern_setter():
    with rig(620) as s:
        op = "nvmlDeviceSetClockOffsets"
        s.inject("drop_symbol", name=op)
        caps = card(s.ctl("probe-caps", "--device", A))
        modern = next(o for o in caps["offsets"] if o["pstate"] == 0 and o["domain"] == "memory")
        equal([caps["capabilities"]["nvml.clock_offsets.getter"], modern["write_support"]],
              ["available", "read_only"], "modern getter and missing setter")
        missing = s.apply("missing-setter", "--memory-offset-mhz", "50", rc=1)
        if "error" in missing:
            equal(missing["error"]["code"], -32004, "missing setter RPC code")
        else:
            equal(missing["outcome"], "rejected", "missing setter preflight")
        equal(s.observe()["writes"], [], "missing setter makes zero calls to any write entry")
        s.inject("restore_symbol", name=op)
        current = dict(kind="clock_offset", domain="memory", pstate=0)
        s.inject("reject_next", field=current)
        denied = s.apply("permission", "--memory-offset-mhz", "50", rc=1)
        equal(denied["steps"][0]["requested"]["pstate"], 0, "permission rejection preserves requested scope")
        writes = s.observe()["writes"]
        equal([(w["symbol"], w["called"], w["accepted"], w["status"]) for w in writes],
              [(op, True, False, "NO_PERMISSION")], "permission denial never falls back to legacy")


def recovery_budget():
    with rig() as s:
        s.apply("spent-recovery", "--power-mw", "200000")
        stop(s.daemon, kill=True)
        s.program(dict(event="inject", fault=dict(kind="reject_restore", field=dict(kind="power_limit"))))
        s.recover(rc=1)
        first = s.observe()
        equal([card(first)["power_limit_mw"], first["writes"][-1]["accepted"], first["writes"][-1]["status"]],
              [200000, False, "NO_PERMISSION"], "refused recovery remains unresolved")
        equal(len([w for w in first["writes"] if w["role"] == "recover-fans"]), 1, "one reserved restore attempt")
        s.recover(rc=1)
        second = s.observe()
        equal(second["writes"], first["writes"], "consumed recovery budget prevents retry")
        s.start()
        status = card(s.status())
        equal(status["pending_transaction"], "spent-recovery", "restart exposes durable unresolved transaction")
        equal(s.observe()["writes"], second["writes"], "automatic restart only verifies spent recovery")
