#!/usr/bin/env python3
"""Independent scanner oracle. Uses exact voltage fractions and enumerates bin boundaries."""

import copy
import json
from bisect import bisect_right
from collections import Counter
from fractions import Fraction
from pathlib import Path


VECTORS = Path(__file__).resolve().parents[3] / "docs/discovery/deep/vectors/oc-scanner.json"
LIMITS = {"max_temp_mc": 80000, "max_power_mw": 250000, "max_voltage_mv": 1100}
SAFE_SAMPLE = {"temp_mc": 45000, "power_mw": 130000, "voltage_mv": 700}
MAX_REQUEST = 20000


def confidence(passed, rounds):
    if not 0 <= passed <= rounds or not rounds:
        return None
    return min(90, int(100 * Fraction(passed, rounds)))


class Stop(Exception):
    def __init__(self, reason, phase="aborted"):
        super().__init__(reason)
        self.phase = phase
        self.reason = reason


def anchor_rows(mv, base, upper, lock):
    if len(mv) > 256 or any(v <= 0 for v in mv) or any(a >= b for a, b in zip(mv, mv[1:])):
        raise Stop("invalid_curve")
    if lock["kind"] == "node" and not 0 <= lock["index"] < len(mv):
        raise Stop("invalid_lock")
    if upper >= len(mv):
        raise Stop("invalid_lock_range")
    low = base + 2
    high = bisect_right(mv, mv[upper] - 30, 0, upper + 1) - 1
    stride = (high - low) // 3
    if stride < 1:
        raise Stop("invalid_anchor_span")
    return [low, low + stride, low + 2 * stride, high]


def fit_curve(mv, indices, offsets):
    result = []
    volts = [mv[i] for i in indices]
    for v in mv:
        right = bisect_right(volts, v)
        if right == 0:
            offset = offsets[0]
        elif right == len(volts):
            offset = offsets[-1]
        else:
            left = right - 1
            fraction = (v - volts[left]) / (volts[right] - volts[left])
            offset = int(offsets[left] + fraction * (offsets[right] - offsets[left]))
        result.append(offset)
    return result


class Reference:
    def __init__(self, case):
        self.c = case
        self.mv = [Fraction(str(v)) for v in case["voltage_mv"]]
        self.fault = case.get("fault", "")
        self.interrupt = case.get("interrupt", "")
        self.original = {"offsets": [-7 if i % 2 == 0 else 3 for i in range(len(self.mv))],
                         "lock": case["initial_lock"]}
        self.device = copy.deepcopy(self.original)
        self.sample_injected = False
        self.limits = {
            key: min(case.get("requested", {}).get(key, default),
                     case.get("device_limits", {}).get(key, default))
            for key, default in LIMITS.items()
        }
        self.r = {"phase": "completed", "reason": None, "restored": False, "candidate": False,
                  "indices": [], "anchor_offsets_mhz": [], "first_two_jumps_mhz": [],
                  "quantum_mhz": None, "first_anchor_loads_mhz": [], "curve_offsets_mhz": None,
                  "stress_rounds": 0, "confidence_pct": None, "quantum_requests": 0, "writes": 0,
                  "cap_mw": 250000, "final_restore_requests": 0, "final_restore_reads": 0}

    def observe(self, event):
        if event == self.c.get("sample_after"):
            self.sample_injected = True
        sample = SAFE_SAMPLE
        if self.sample_injected:
            status = self.c.get("sample_status")
            if status == "missing":
                raise Stop("telemetry_unavailable")
            if status == "stale":
                raise Stop("stale_input")
            sample = self.c.get("sample", sample)
        for field, reason in (("temp_mc", "temperature_limit"), ("power_mw", "power_limit"),
                              ("voltage_mv", "voltage_limit")):
            if sample[field] >= self.limits["max_" + field]:
                raise Stop(reason)

    def stop_if_interrupted(self, event):
        if self.interrupt == event + "_cancel":
            raise Stop("cancelled", "cancelled")
        if self.interrupt == "safeguard_" + event:
            self.r["cap_mw"] = 135000
            raise Stop("safeguard_clamped")

    def quantized(self, request):
        granularity = self.c["readback_quantum_mhz"]
        return (request + self.c.get("quantizer_bias_mhz", 0)) // granularity * granularity

    def measure(self):
        self.r["writes"] += 1
        if self.fault != "zero_ignored":
            self.device["offsets"] = [0] * len(self.mv)
        if any(self.device["offsets"]):
            raise Stop("zero_readback_mismatch")
        if self.mv[0] >= self.limits["max_voltage_mv"]:
            raise Stop("voltage_limit")
        for request in range(1, MAX_REQUEST + 1):
            self.r["quantum_requests"] += 1
            self.r["writes"] += 1
            old = self.device["offsets"][0]
            effective = self.quantized(request)
            if self.fault == "quantum_stuck" or (self.fault == "decreasing_quantum_readback" and request == 16):
                effective = 0
            self.device["offsets"][0] = effective
            self.device["lock"] = {"kind": "node", "index": 0}
            if self.fault == "partial_offset_write" and request == 11:
                raise Stop("offset_readback_failed")
            if effective < old:
                raise Stop("nonmonotonic_readback")
            if effective > old:
                self.r["first_two_jumps_mhz"].append(request)
            self.observe("quantum_write")
            self.stop_if_interrupted("quantum")
            if len(self.r["first_two_jumps_mhz"]) == 2:
                first, second = self.r["first_two_jumps_mhz"]
                self.r["quantum_mhz"] = second - first
                return second - first
        raise Stop("quantum_unknown")

    def probe_load(self, anchor, index, request):
        if self.mv[index] >= self.limits["max_voltage_mv"]:
            raise Stop("voltage_limit")
        self.r["writes"] += 1
        bins = self.c.get("first_anchor_jumps_mhz") if anchor == 0 else None
        effective = self.quantized(request)
        if bins is not None:
            position = bisect_right(bins, request)
            effective = bins[position - 1] if position else 0
        self.device["offsets"][index] = effective
        self.device["lock"] = {"kind": "node", "index": index}
        if anchor == 0:
            self.r["first_anchor_loads_mhz"].append(request)
        outcome = {"driver_reset": "driver_reset", "disconnected_load": "device_lost",
                   "persistent_loss": "device_lost", "throttled": "throttled"}.get(self.fault)
        if outcome:
            raise Stop(outcome)
        self.observe("first_load")
        self.stop_if_interrupted("probe")
        return request <= self.c["last_stable_offset_mhz"][anchor]

    def solve_anchor(self, anchor, index, q):
        first = 7 * q
        if first > MAX_REQUEST:
            raise Stop("probe_limit")
        if not self.probe_load(anchor, index, first):
            if self.probe_load(anchor, index, 0):
                return 0
            raise Stop("load_unavailable" if anchor == 0 else "zero_offset_failed")
        if anchor == 0 and self.fault == "anchor_stuck":
            self.r["writes"] += MAX_REQUEST - first
            raise Stop("probe_limit")
        if anchor == 0 and "first_anchor_jumps_mhz" in self.c:
            requests = (r for r in self.c["first_anchor_jumps_mhz"] if r > first)
        else:
            bias = self.c.get("quantizer_bias_mhz", 0)
            next_crossing = (first + bias) // q * q + q - bias
            requests = range(next_crossing, MAX_REQUEST + 1, q)
        previous = first
        for request in requests:
            self.r["writes"] += request - previous - 1
            if not self.probe_load(anchor, index, request):
                return max(0, previous - 4 * q)
            previous = request
        self.r["writes"] += MAX_REQUEST - previous
        raise Stop("probe_limit")

    def stress(self, curve):
        self.r["writes"] += 1
        self.device = {"offsets": list(curve), "lock": {"kind": "none"}}
        if self.fault == "candidate_mismatch":
            self.device["offsets"][0] += 1
        if self.device["offsets"] != curve:
            raise Stop("candidate_mismatch")
        results = self.c.get("stress_results", [True] * 10)
        assert len(results) == 10
        passed = 0
        for ok in results:
            if self.fault == "stress_driver_reset":
                raise Stop("driver_reset")
            interior = self.c.get("unstable_interior_index")
            if interior is not None and self.device["offsets"][interior] > self.c["interior_max_offset_mhz"]:
                ok = False
            passed += int(ok)
            self.r["stress_rounds"] += 1
            self.r["confidence_pct"] = confidence(passed, self.r["stress_rounds"])
            self.stop_if_interrupted("stress")

    def restore(self):
        self.r["writes"] += 1
        self.r["final_restore_requests"] += 1
        applied = self.fault not in ("persistent_loss", "restore_rejected")
        ack = applied and self.fault != "restore_ack_lost"
        if applied:
            self.device = copy.deepcopy(self.original)
            if self.fault == "restore_lock_mismatch":
                self.device["lock"] = {"kind": "none"}
            if self.fault == "restore_row_mismatch":
                self.device["offsets"][-1] += 1
        if self.r["phase"] == "completed":
            try:
                self.stop_if_interrupted("restore")
                self.stop_if_interrupted("restoring")
            except Stop as end:
                self.r.update(phase=end.phase, reason=end.reason)
        self.r["final_restore_reads"] += 1
        if not ack:
            raise Stop("restore_rejected", "restore_failed")
        if self.fault == "restore_read_error":
            raise Stop("restore_readback_failed", "restore_failed")
        if self.device != self.original:
            raise Stop("restore_mismatch", "restore_failed")
        self.r["restored"] = True
        if self.r["phase"] == "completed":
            self.observe("final_restore")

    def run(self):
        try:
            indices = anchor_rows(self.mv, self.c["base_index"], self.c["upper_lock_index"], self.c["initial_lock"])
            self.observe("start")
        except Stop as end:
            self.r.update(phase="rejected", reason=end.reason)
            return self.r
        curve = None
        try:
            q = self.measure()
            self.r["writes"] += 1
            if self.fault == "measurement_restore_rejected":
                raise Stop("measurement_restore_failed")
            self.device = copy.deepcopy(self.original)
            for anchor, index in enumerate(indices):
                offset = self.solve_anchor(anchor, index, q)
                self.r["indices"].append(index)
                self.r["anchor_offsets_mhz"].append(offset)
            curve = fit_curve(self.mv, indices, self.r["anchor_offsets_mhz"])
            self.stress(curve)
        except Stop as end:
            self.r.update(phase=end.phase, reason=end.reason)
        try:
            self.restore()
        except Stop as end:
            self.r.update(phase=end.phase, reason=end.reason)
        if self.r["phase"] == "completed":
            assert self.r["restored"] and curve is not None
            self.r.update(candidate=True, curve_offsets_mhz=curve)
        return self.r


def main():
    suite = json.loads(VECTORS.read_text(encoding="utf-8"))
    assert suite["version"] == 1
    ids = set()
    counts = Counter()
    for case in suite["cases"]:
        name = case["id"]
        assert name not in ids, name
        ids.add(name)
        counts[case["kind"]] += 1
        if case["kind"] == "stress":
            actual = {"confidence_pct": confidence(case["passed"], case["rounds"])}
            expected = {"confidence_pct": case["confidence_pct"]}
        else:
            assert case["kind"] == "scan", case["kind"]
            inputs = dict(suite["defaults"])
            inputs.update(case)
            actual = Reference(inputs).run()
            expected = case["expect"]
        for key, value in expected.items():
            assert actual[key] == value, (name, key, actual[key], value)
    assert dict(counts) == suite["case_counts"], (dict(counts), suite["case_counts"])
    print("{} OC scanner golden cases passed (independent Python reference)".format(len(ids)))


if __name__ == "__main__":
    main()
