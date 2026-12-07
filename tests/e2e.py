import sys

from device_cases import (dual_transactions, external_fan, external_repeated_value, mixed_status,
                          modern_setter, operator_reset, recovery_budget, safeguard, scanner, startup, watchdog)

from support import A, B, card, equal, rig, stop, suite, value


def clocks(driver):
    with rig(driver) as s:
        caps = s.ctl("probe-caps")["devices"]
        observed = s.observe()
        expected = [A] if driver == 535 else [A, B]
        equal(sorted(d["identity"]["bdf"] for d in caps), expected, "device enumeration")
        for bdf in expected:
            equal(card({"devices": caps}, bdf)["identity"], card(observed, bdf)["identity"], "binding")
        pstate = 4294967295 if driver == 535 else 0
        op = "nvmlDeviceSetMemClkVfOffset" if driver == 535 else "nvmlDeviceSetClockOffsets"
        args = ["--memory-offset-mhz", "50"]
        report = s.apply("auto-success", *args)
        equal(report["outcome"], "applied", "CLI trial result")
        expected_field = {"kind": "clock_offset", "domain": "memory", "pstate": pstate, "mhz": 50}
        step = report["steps"][0]
        equal([step["requested"], step["readback"]], [expected_field] * 2, "resolved offset and readback")
        equal(s.apply("auto-success", *args), report, "idempotent receipt")
        equal(value(card(s.status())["settings"], "clock_offset", domain="memory", pstate=pstate),
              expected_field, "CLI offset readback")
        writes = s.observe()["writes"]
        equal([(w["symbol"], w["called"], w["accepted"], w["pid"], w["readback"]) for w in writes],
              [(op, True, True, s.daemon.pid, expected_field)], "one attributed device write")
        if driver == 570:
            before = len(writes)
            reject = s.apply("modern-refused", *args, bdf=B, rc=1)
            equal(reject["steps"][0]["requested"]["pstate"], 0, "rejected modern scope")
            writes = s.observe()["writes"][before:]
            equal([(w["bdf"], w["symbol"], w["status"], w["called"], w["changed"]) for w in writes],
                  [(B, op, "NOT_SUPPORTED", True, False)], "modern rejection and zero fallback writes")
            equal(value(card(s.status(B), B)["settings"], "clock_offset", domain="memory", pstate=0)["mhz"],
                  0, "rejected device state")


def stop_post():
    with rig() as s:
        s.apply("try-1", "--timeout-s", "30", "--power-mw", "200000", "--fan", "0=63")
        s.program({"event": "at", "at_ms": 10})
        stop(s.daemon, kill=True)
        equal(s.daemon.returncode, -9, "controller SIGKILL")
        before = s.observe()
        equal([card(before)["fans"][0]["mode"], card(before)["power_limit_mw"]],
              ["manual", 200000], "independent pre-cleanup observer")
        s.program({"event": "at", "at_ms": 11})
        s.recover()
        first = s.observe()
        writes = first["writes"][len(before["writes"]):]
        equal(sorted((w["operation"], w["role"], w["readback_status"]) for w in writes),
              [("set_fan", "recover-fans", "ok"), ("set_power_limit", "recover-fans", "ok")],
              "independent recovery process and readbacks")
        equal(len({w["pid"] for w in writes} - {s.daemon.pid}), 1, "recovery PID")
        s.program({"event": "at", "at_ms": 12})
        s.recover()
        final = s.observe()
        equal([card(final)["fans"][0]["mode"], card(final)["power_limit_mw"]], ["auto", 240000],
              "recovered physical settings")
        equal(final["writes"], first["writes"], "second recovery adds no writes")


if __name__ == "__main__":
    sys.exit(suite("process", [("clock-auto-535", lambda: clocks(535)),
                               ("clock-auto-570-and-denial", lambda: clocks(570)),
                               ("modern-missing-or-denied-setter", modern_setter),
                               ("two-live-trials-and-lost-ack", dual_transactions),
                               ("sim-mixed-status", mixed_status), ("sim-scanner-four-anchors", scanner),
                               ("six-pin-75-percent", lambda: safeguard(120000, 240000, 180000)),
                               ("six-pin-board-floor", lambda: safeguard(204000, 240000, 204000)),
                               ("six-pin-preserve-lower-cap", lambda: safeguard(120000, 144000, 144000)),
                               ("withdraw-xid", lambda: watchdog("xid")),
                               ("withdraw-thermal", lambda: watchdog("temperature")),
                               ("withdraw-deadline", lambda: watchdog("timeout")),
                               ("guarded-startup", startup), ("operator-black-screen-reset", operator_reset),
                               ("external-same-value", external_repeated_value),
                               ("owned-and-external-fans", external_fan),
                               ("failed-recovery-budget", recovery_budget),
                               ("kill-and-independent-recovery", stop_post)]))
