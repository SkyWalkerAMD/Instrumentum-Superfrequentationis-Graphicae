"""Exercise v0.4 through installed clients and isolated simulator processes."""
import hashlib
import json
import os
from pathlib import Path
import pwd
import shutil
import signal
import socket
import struct
import subprocess
import sys

from support import A, B, card, command, equal, rig, stop, suite, until

AMD = "0000:7e:00.0"


def observations(s, device=None):
    args = ["--sim", "telemetry", "gpu"]
    if device:
        args.extend(["--device", device])
    return s.ctl(*args)


def stress(s, action, *args):
    return s.ctl("--sim", "stress", action, *args)


def status(s, job):
    return stress(s, "status", "--device", job["binding"]["bdf"],
                  "--run-id", str(job["run_id"]))


def rpc(s, method, params, failure=False):
    request = json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params)).encode()
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(15)
        stream.connect(s.socket)
        stream.sendall(struct.pack("!I", len(request)) + request)
        with stream.makefile("rb") as reader:
            length, = struct.unpack("!I", reader.read(4))
            if not 0 < length <= 65536:
                raise AssertionError("invalid public response length")
            reply = json.loads(reader.read(length))
    equal((reply["jsonrpc"], reply["id"]), ("2.0", 1), method)
    if failure:
        if "result" in reply or reply.get("error", {}).get("code", 0) >= 0:
            raise AssertionError("expected a typed rejection from {}".format(method))
        return reply["error"]
    if "error" in reply:
        raise AssertionError("{}: {}".format(method, reply["error"]))
    return reply["result"]


def terminal(s, job):
    def check():
        record = status(s, job)
        equal(record["binding"], job["binding"], "job binding")
        equal(record["run_id"], job["run_id"], "job identity")
        return record if record["termination_reason"] is not None else None
    return until(check, "stress terminal", timeout=45, live=s.daemon)


def inventory():
    with rig() as s:
        baseline = s.observe()["writes"]
        snapshot = observations(s)
        equal(snapshot["simulated"], True, "observation mode")
        bound = {item["binding"]["bdf"]: item for item in snapshot["devices"]}
        equal(len(bound), len(snapshot["devices"]), "unique GPU addresses")
        equal(bound[AMD]["binding"]["vendor"], "amd", "independent AMD inventory")
        equal(bound[A]["binding"]["vendor"], "nvidia", "NVIDIA inventory")
        compact = rpc(s, "gpu.inventory", {"require_sim": True})
        equal([item["binding"] for item in compact["devices"]],
              [item["binding"] for item in snapshot["devices"]], "lightweight inventory")
        equal([item["readings"] for item in compact["devices"]],
              [[] for _ in bound], "inventory carries identities only")
        for address in (A, B, AMD):
            only = observations(s, address)["devices"]
            equal([item["binding"] for item in only], [bound[address]["binding"]], "BDF filter")
            if not only[0]["readings"]:
                raise AssertionError("simulated device did not provide any observations")
            for item in only[0]["readings"]:
                if item["key"]["device_id"] not in (address, only[0]["binding"]["uuid"]):
                    raise AssertionError("reading was attributed to another GPU")
        equal(s.observe()["writes"], baseline, "observing devices must not tune hardware")


def completed_workloads():
    with rig() as s:
        baseline = s.observe()["writes"]
        for index, workload in enumerate(("vram", "interconnect")):
            address = (A, AMD)[index]
            job = stress(s, "start", "--device", address, "--workload", workload,
                         "--expected-min-work", "4097", "--timeout-ms", "30000", "--seed", "17")
            result = terminal(s, job)
            equal(result["binding"]["bdf"], address, "completed device")
            equal(result["simulated"], True, "synthetic mode")
            equal(result["termination_reason"], "completed", "completed reason")
            equal(result["expected_min_work"], 4097, "accepted positive minimum")
            equal(result["data_errors"], 0, "independent comparison")
            equal(result["passed"], True, "terminal verdict")
            if result["completed_work"] < result["expected_min_work"]:
                raise AssertionError("successful result lacks the requested work")
            unused = "interconnect_gb_s" if workload == "vram" else "vram_gib_s"
            equal(result[unused], None, "other workload bandwidth")
        equal(s.observe()["writes"], baseline, "independent stress does not change tuning")


def early_cancel():
    with rig() as s:
        baseline = s.observe()["writes"]
        job = stress(s, "start", "--device", A, "--workload", "interconnect",
                     "--expected-min-work", "268435456", "--timeout-ms", "60000", "--seed", "4")

        def progressed():
            current = status(s, job)
            if current["termination_reason"] is not None:
                raise AssertionError("long job ended before cancellation: {}".format(current))
            return current if current["completed_work"] else None

        partial = until(progressed, "positive verified work", timeout=30, live=s.daemon)
        stress(s, "cancel", "--device", A, "--run-id", str(job["run_id"]))
        result = terminal(s, job)
        equal(result["termination_reason"], "cancelled", "explicit cancellation")
        equal(result["data_errors"], 0, "clean partial data")
        equal(result["passed"], False, "early termination verdict")
        if not partial["completed_work"] <= result["completed_work"] < result["expected_min_work"]:
            raise AssertionError("invalid or lost partial comparison count")
        equal(status(s, job), result, "immutable terminal")
        equal(s.observe()["writes"], baseline, "cancelling the worker does not touch hardware")


def disconnect_mid_run_completes():
    with rig() as s:
        baseline = s.observe()["writes"]
        bindings = {item["binding"]["bdf"]: item["binding"] for item in
                    rpc(s, "gpu.inventory", {"require_sim": True})["devices"]}
        binding = bindings[A]
        payload = json.dumps({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "stress.start",
            "params": {
                "binding": binding,
                "workload": "vram",
                "expected_min_work": 16384,
                "timeout_ms": 30000,
                "seed": 29,
                "require_sim": True,
            },
        }).encode("utf-8")
        starter = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            starter.settimeout(15)
            starter.connect(s.socket)
            starter.sendall(struct.pack("!I", len(payload)) + payload)
            with starter.makefile("rb") as reader:
                length, = struct.unpack("!I", reader.read(4))
                if not 0 < length <= 65536:
                    raise AssertionError("invalid public response length")
                reply = json.loads(reader.read(length))
        finally:
            starter.close()
        equal((reply["jsonrpc"], reply["id"]), ("2.0", 1), "raw stress.start")
        if "error" in reply:
            raise AssertionError("stress.start failed: {}".format(reply["error"]))
        job = reply["result"]
        equal(job["binding"], binding, "started disconnect-run binding")
        equal(job["termination_reason"], None, "run still active when starter disconnects")
        equal(job["passed"], False, "in-progress run not yet passed")

        def finished():
            record = rpc(s, "stress.status", {
                "binding": binding,
                "run_id": job["run_id"],
                "require_sim": True,
            })
            equal(record["binding"], binding, "polled disconnect-run binding")
            equal(record["run_id"], job["run_id"], "polled disconnect-run identity")
            return record if record["termination_reason"] is not None else None

        result = until(finished, "post-disconnect stress completion", timeout=45, live=s.daemon)
        equal(result["simulated"], True, "post-disconnect synthetic mode")
        equal(result["termination_reason"], "completed", "client disconnect must not cancel stress")
        equal(result["expected_min_work"], 16384, "post-disconnect minimum work")
        equal(result["completed_work"], 16384, "post-disconnect completed work")
        equal(result["data_errors"], 0, "post-disconnect zero data errors")
        equal(result["passed"], True, "post-disconnect terminal verdict")
        equal(result["interconnect_gb_s"], None, "vram workload leaves interconnect rate null")
        equal(s.observe()["writes"], baseline, "post-disconnect stress does not touch hardware")


def accept_sim_readonly_and_amd_routing():
    with rig() as s:
        baseline = s.observe()["writes"]
        nv = s.ctl("accept", "--sim", "--readonly")
        equal(nv["version"], 1, "readonly NVIDIA report version")
        equal(nv["mode"], "sim", "readonly NVIDIA report mode")
        equal(nv["profile"], "v04_readonly", "readonly NVIDIA profile")
        equal(nv["reversible_trial_secs"], 0, "readonly NVIDIA trial seconds")
        equal(nv["passed"], True, "readonly NVIDIA verdict")
        equal([step["step"] for step in nv["steps"]],
              ["connection", "gpu_inventory", "gpu_observations", "probe_caps", "baseline"],
              "readonly NVIDIA five-step layout")
        equal([step["outcome"] for step in nv["steps"]], ["passed"] * 5,
              "readonly NVIDIA all steps passed")
        nv_serialized = json.dumps(nv, sort_keys=True)
        for private in (A, B, AMD):
            if private in nv_serialized:
                raise AssertionError("readonly NVIDIA acceptance leaked BDF " + private)
        equal(s.observe()["writes"], baseline, "readonly NVIDIA acceptance made zero writes")

        amd = s.ctl("accept", "--sim", "--readonly", "--device", AMD, rc=1)
        equal(amd["version"], 1, "readonly AMD report version")
        equal(amd["mode"], "sim", "readonly AMD report mode")
        equal(amd["profile"], "v04_readonly", "readonly AMD profile")
        equal(amd["reversible_trial_secs"], 0, "readonly AMD trial seconds")
        equal(amd["passed"], False, "readonly simulated AMD verdict")
        equal([step["step"] for step in amd["steps"]],
              ["connection", "gpu_inventory", "gpu_observations", "amd_tuning_read", "amd_write_rejection"],
              "readonly AMD five-step layout")
        equal([step["outcome"] for step in amd["steps"][:4]], ["passed"] * 4,
              "readonly AMD steps 0-3 passed")
        equal((amd["steps"][4]["outcome"], amd["steps"][4]["reason"]),
              ("unsupported", "simulated_amd_write_enabled"),
              "readonly simulated AMD write rejection")
        amd_serialized = json.dumps(amd, sort_keys=True)
        for private in (A, B, AMD):
            if private in amd_serialized:
                raise AssertionError("readonly AMD acceptance leaked BDF " + private)
        equal(s.observe()["writes"], baseline, "readonly AMD acceptance made zero writes")


def tuning():
    with rig() as s:
        bindings = {item["binding"]["bdf"]: item["binding"] for item in
                    rpc(s, "gpu.inventory", {"require_sim": True})["devices"]}
        nv = {"binding": bindings[A], "domain": "graphics", "require_sim": True}
        amd = {"binding": bindings[AMD], "require_sim": True}
        curve = rpc(s, "vf.read", nv)["curve"]
        index = len(curve["points"]) // 2
        old_offset = int(curve["points"][index]["offset_mhz"])
        new_offset = old_offset - 15
        other = dict(nv, binding=bindings[B])
        other_curve = rpc(s, "vf.read", other)["curve"]
        changed = rpc(s, "vf.write", dict(nv, points=[dict(index=index, offset_mhz=new_offset)]))
        equal(changed["cached"], False, "write bypasses V/F cache to verify")
        fresh = rpc(s, "vf.read", nv)
        equal(fresh["curve"]["points"][index]["offset_mhz"], new_offset, "no stale V/F after write")
        rpc(s, "vf.write", dict(nv, points=[dict(index=i, offset_mhz=0) for i in range(257)]),
            failure=True)
        equal(rpc(s, "vf.read", nv)["curve"], fresh["curve"], "rejected write is atomic")
        equal(rpc(s, "vf.read", other)["curve"], other_curve, "second card is isolated")
        rpc(s, "vf.write", dict(nv, points=[dict(index=index, offset_mhz=old_offset)]))
        equal(rpc(s, "vf.read", nv)["curve"], curve, "simulated V/F restore")

        state = rpc(s, "amd.tuning.read", amd)
        initial = state["tuning"]
        candidate = dict(initial, voltage_offset_mv=-10)
        equal(len(candidate["fan_curve"]), 5, "five fan anchors")
        equal(rpc(s, "amd.tuning.write", dict(amd, tuning=candidate))["tuning"], candidate,
              "signed voltage offset round trip")
        for invalid in (dict(candidate, core_min_mhz=candidate["core_max_mhz"] + 1),
                        dict(candidate, fan_curve=candidate["fan_curve"][:-1])):
            rpc(s, "amd.tuning.write", dict(amd, tuning=invalid), failure=True)
            equal(rpc(s, "amd.tuning.read", amd)["tuning"], candidate, "atomic AMD validation")
        minimum = state["capabilities"]["voltage_offset_mv"]["min"]
        below_minimum = dict(candidate, voltage_offset_mv=minimum - 1000)
        rpc(s, "amd.tuning.write", dict(amd, tuning=below_minimum), failure=True)
        clamped = rpc(s, "amd.tuning.write", dict(amd, tuning=below_minimum, clamp=True))
        equal(clamped["tuning"], dict(candidate, voltage_offset_mv=minimum), "explicit AMD clamp")
        equal(rpc(s, "amd.tuning.read", amd)["tuning"], clamped["tuning"], "effective readback")
        rpc(s, "amd.tuning.write", dict(amd, tuning=initial))
        equal(rpc(s, "amd.tuning.read", amd)["tuning"], initial, "simulated AMD restore")


def cli_inventory_and_tuning():
    with rig() as s:
        baseline = s.observe()["writes"]
        inv = s.ctl("--sim", "telemetry", "inventory")
        equal(inv["simulated"], True, "cli inventory mode")
        bound = {item["binding"]["bdf"]: item for item in inv["devices"]}
        equal(len(bound), len(inv["devices"]), "cli unique inventory addresses")
        equal(bound[A]["binding"]["vendor"], "nvidia", "cli NVIDIA inventory")
        equal(bound[B]["binding"]["vendor"], "nvidia", "cli second NVIDIA inventory")
        equal(bound[AMD]["binding"]["vendor"], "amd", "cli AMD inventory")
        equal([item["readings"] for item in inv["devices"]],
              [[] for _ in inv["devices"]], "cli inventory readings empty")
        scoped_inv = s.ctl("--sim", "telemetry", "inventory", "--device", AMD)
        equal(scoped_inv["simulated"], True, "cli scoped inventory mode")
        equal([item["binding"] for item in scoped_inv["devices"]],
              [bound[AMD]["binding"]], "cli scoped AMD inventory")
        equal(scoped_inv["devices"][0]["readings"], [], "cli scoped inventory readings empty")
        inv_text = command([s.bin["isgctl"], "--socket", s.socket, "--sim", "telemetry", "inventory"])
        for token in (A, B, AMD, "PROVIDER"):
            if token not in inv_text:
                raise AssertionError("cli inventory text missing {}".format(token))
        equal(s.observe()["writes"], baseline, "cli inventory made zero writes")

        vf_base = s.ctl("--sim", "vf", "read", "--device", A, "--domain", "graphics", "--table", "base")
        equal(vf_base["simulated"], True, "cli vf read base mode")
        equal(vf_base["binding"], bound[A]["binding"], "cli vf read base binding")
        equal(vf_base["domain"], "graphics", "cli vf read base domain")
        equal(vf_base["table"], "base", "cli vf read base table")
        equal(vf_base["cached"], False, "cli vf read base uncached")
        equal(vf_base["source"], "sim.nvidia.graphics.base", "cli vf read base source")
        if any(p["offset_mhz"] != 0 for p in vf_base["curve"]["points"]):
            raise AssertionError("cli vf base table contained nonzero offsets")

        vf_cur = s.ctl("--sim", "vf", "read", "--device", A, "--domain", "graphics", "--table", "current")
        equal(vf_cur["simulated"], True, "cli vf read current mode")
        equal(vf_cur["table"], "current", "cli vf read current table")
        equal(vf_cur["source"], "sim.nvidia.graphics.current", "cli vf read current source")

        vf_b_before = s.ctl("--sim", "vf", "read", "--device", B, "--table", "current")
        idx = len(vf_cur["curve"]["points"]) // 2
        old_offset = int(vf_cur["curve"]["points"][idx]["offset_mhz"])
        new_offset = old_offset - 15
        vf_written = s.ctl("--sim", "vf", "write", "--device", A, "--domain", "graphics",
                           "--point", "{}={}".format(idx, new_offset))
        equal(vf_written["simulated"], True, "cli vf write mode")
        equal(vf_written["table"], "current", "cli vf write table")
        equal(vf_written["cached"], False, "cli vf write bypasses cache")
        equal(int(vf_written["curve"]["points"][idx]["offset_mhz"]), new_offset,
              "cli vf write readback offset")

        vf_after = s.ctl("--sim", "vf", "read", "--device", A, "--table", "current")
        equal(int(vf_after["curve"]["points"][idx]["offset_mhz"]), new_offset,
              "cli vf current reflects write")
        vf_b_after = s.ctl("--sim", "vf", "read", "--device", B, "--table", "current")
        equal(vf_b_after["curve"], vf_b_before["curve"], "cli vf write isolates second NVIDIA card")

        restore_points = json.dumps([dict(index=idx, offset_mhz=old_offset)])
        vf_restored = s.ctl("--sim", "vf", "write", "--device", A, "--points", restore_points)
        equal(vf_restored["cached"], False, "cli vf restore uncached")
        equal(vf_restored["curve"], vf_cur["curve"], "cli vf restore matches baseline")
        equal(s.ctl("--sim", "vf", "read", "--device", A, "--table", "current")["curve"],
              vf_cur["curve"], "cli vf restored readback")

        amd_state = s.ctl("--sim", "amd-tuning", "read", "--device", AMD)
        equal(amd_state["simulated"], True, "cli amd-tuning read mode")
        equal(amd_state["binding"], bound[AMD]["binding"], "cli amd-tuning read binding")
        initial_tuning = amd_state["tuning"]
        equal(len(initial_tuning["fan_curve"]), 5, "cli amd-tuning five fan anchors")

        expected_pure = {
            "core_min_mhz": 600,
            "core_max_mhz": 2500,
            "voltage_offset_mv": -25,
            "fan_curve": [
                {"temperature_c": 35, "duty_percent": 10},
                {"temperature_c": 50, "duty_percent": 30},
                {"temperature_c": 65, "duty_percent": 55},
                {"temperature_c": 80, "duty_percent": 80},
                {"temperature_c": 95, "duty_percent": 100},
            ],
        }
        pure_written = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--core-min-mhz", "600",
            "--core-max-mhz", "2500",
            "--voltage-offset-mv", "-25",
            "--fan-point", "35=10",
            "--fan-point", "50=30",
            "--fan-point", "65=55",
            "--fan-point", "80=80",
            "--fan-point", "95=100",
        )
        equal(pure_written["tuning"], expected_pure, "cli amd-tuning pure-flags write")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["tuning"],
              expected_pure, "cli amd-tuning pure-flags readback")

        state_file = s.base / "amd-tuning-state.json"
        state_file.write_text(json.dumps(amd_state), encoding="utf-8")
        expected_overlay = dict(initial_tuning, voltage_offset_mv=-15)
        overlay_written = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--tuning", "@" + str(state_file),
            "--voltage-offset-mv", "-15",
        )
        equal(overlay_written["tuning"], expected_overlay, "cli amd-tuning JSON + override")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["tuning"],
              expected_overlay, "cli amd-tuning JSON + override readback")

        minimum = amd_state["capabilities"]["voltage_offset_mv"]["min"]
        below_minimum = minimum - 50
        rejected = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--tuning", "@" + str(state_file),
            "--voltage-offset-mv", str(below_minimum),
            rc=1,
        )
        equal(rejected["error"]["code"], -32602, "cli amd-tuning out-of-range strict reject")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["tuning"],
              expected_overlay, "cli amd-tuning strict reject preserves state")

        clamped = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--tuning", "@" + str(state_file),
            "--voltage-offset-mv", str(below_minimum),
            "--clamp",
        )
        expected_clamped = dict(initial_tuning, voltage_offset_mv=minimum)
        equal(clamped["tuning"], expected_clamped, "cli amd-tuning explicit clamp")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["tuning"],
              expected_clamped, "cli amd-tuning clamped readback")

        restored_amd = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--tuning", "@" + str(state_file),
        )
        equal(restored_amd["tuning"], initial_tuning, "cli amd-tuning restore")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["tuning"],
              initial_tuning, "cli amd-tuning restored readback")


def v2_recording_and_offline_replay():
    with rig() as s:
        baseline = s.observe()["writes"]
        rec = s.ctl("record", "start", "--format", "v2",
                    "--max-duration-secs", "120", "--max-bytes", "4194304")
        equal(rec["active"], True, "v2 recording active")
        equal(rec["version"], 2, "v2 recording start version")
        if rec["recording_id"] <= 0:
            raise AssertionError("expected nonzero v2 recording ID")

        s.inject("advance", ms=10)
        nv_job = stress(s, "start", "--device", A, "--workload", "vram",
                        "--expected-min-work", "4097", "--timeout-ms", "30000", "--seed", "19")
        nv_done = terminal(s, nv_job)
        equal(nv_done["termination_reason"], "completed", "v2 recorded NVIDIA vram completed")
        equal(nv_done["passed"], True, "v2 recorded NVIDIA vram passed")

        s.inject("advance", ms=10)
        amd_job = stress(s, "start", "--device", AMD, "--workload", "interconnect",
                         "--expected-min-work", "268435456", "--timeout-ms", "60000", "--seed", "23")

        def amd_progressed():
            current = status(s, amd_job)
            if current["termination_reason"] is not None:
                raise AssertionError("AMD interconnect job ended before cancel: {}".format(current))
            return current if current["completed_work"] else None

        until(amd_progressed, "positive AMD interconnect work", timeout=30, live=s.daemon)
        stress(s, "cancel", "--device", AMD, "--run-id", str(amd_job["run_id"]))
        amd_done = terminal(s, amd_job)
        equal(amd_done["termination_reason"], "cancelled", "v2 recorded AMD interconnect cancelled")
        equal(amd_done["passed"], False, "v2 recorded AMD interconnect not passed")

        path = s.base / "v2-session.jsonl"
        receipt = s.ctl("record", "stop", "--output", str(path))
        equal(receipt["active"], False, "v2 recording stopped")
        equal(receipt["version"], 2, "v2 recording stop version")
        equal(receipt["bytes"], path.stat().st_size, "v2 recording byte length")
        equal(s.observe()["writes"], baseline, "v2 recording and stress made zero hardware writes")

        stop(s.daemon)
        stop(s.sim)
        equal(s.daemon.returncode, 0, "daemon completed clean shutdown before v2 replay")
        if s.sim.returncode not in (0, -signal.SIGTERM):
            raise AssertionError("unexpected simulator exit code: {}".format(s.sim.returncode))

        lines = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]
        if not lines or any(entry["version"] != 2 for entry in lines):
            raise AssertionError("expected strictly version 2 recording lines")
        kinds = {entry["kind"] for entry in lines}
        for required in ("gpu_observations", "stress_status"):
            if required not in kinds:
                raise AssertionError("v2 recording missing {} entries".format(required))

        absent_sock = str(s.base / "offline-absent.sock")
        replay = json.loads(command([
            s.bin["isgctl"], "--socket", absent_sock, "--json", "record", "replay", str(path),
        ]))
        equal(replay["version"], 2, "offline v2 replay version")
        equal(replay["entry_count"], len(lines), "offline v2 replay entry count")
        equal(replay["entries"], lines, "offline v2 replay entries match file")

        recorded_obs = replay["gpu_observations"]
        if not recorded_obs:
            raise AssertionError("offline v2 replay missing gpu_observations")
        obs = recorded_obs["observations"]
        equal(obs["simulated"], True, "replayed observations simulated mode")
        obs_by_bdf = {item["binding"]["bdf"]: item for item in obs["devices"]}
        equal(obs_by_bdf[A]["provider"], "sim.nvml", "replayed NVIDIA observation provider")
        equal(obs_by_bdf[AMD]["provider"], "sim-amdgpu", "replayed AMD observation provider")
        if not obs_by_bdf[A]["readings"] or not obs_by_bdf[AMD]["readings"]:
            raise AssertionError("replayed multi-vendor observations lacked readings")

        runs = {item["status"]["run_id"]: item for item in replay["stress_runs"]}
        equal(len(runs), 2, "offline v2 replay captured both stress runs")
        nv_run = runs[nv_done["run_id"]]
        amd_run = runs[amd_done["run_id"]]
        equal(nv_run["gap_after"], False, "replayed NVIDIA run had no gap after")
        equal(amd_run["gap_after"], False, "replayed AMD run had no gap after")

        nv_status = nv_run["status"]
        equal(nv_status["binding"], nv_done["binding"], "replayed NVIDIA stress binding")
        equal(nv_status["workload"], "vram", "replayed NVIDIA stress workload")
        equal(nv_status["termination_reason"], "completed", "replayed NVIDIA terminal reason")
        equal(nv_status["passed"], True, "replayed NVIDIA passed verdict")
        equal(nv_status["data_errors"], 0, "replayed NVIDIA zero data errors")
        if nv_status["completed_work"] < nv_status["expected_min_work"]:
            raise AssertionError("replayed NVIDIA completed work below minimum")
        equal(nv_status["backend"], "simulator", "replayed NVIDIA backend")
        equal(("vram_gib_s" in nv_status, "interconnect_gb_s" in nv_status),
              (True, True), "replayed NVIDIA unit fields present")
        equal((nv_status["vram_gib_s"], nv_status["interconnect_gb_s"]),
              (None, None), "replayed simulated NVIDIA bandwidth fields stay null")

        amd_status = amd_run["status"]
        equal(amd_status["binding"], amd_done["binding"], "replayed AMD stress binding")
        equal(amd_status["workload"], "interconnect", "replayed AMD stress workload")
        equal(amd_status["termination_reason"], "cancelled", "replayed AMD terminal reason")
        equal(amd_status["passed"], False, "replayed AMD cancelled verdict")
        equal(amd_status["data_errors"], 0, "replayed AMD zero data errors")
        if not 0 < amd_status["completed_work"] < amd_status["expected_min_work"]:
            raise AssertionError("replayed AMD partial work out of range")
        equal(amd_status["backend"], "simulator", "replayed AMD backend")
        equal(("vram_gib_s" in amd_status, "interconnect_gb_s" in amd_status),
              (True, True), "replayed AMD unit fields present")
        equal((amd_status["vram_gib_s"], amd_status["interconnect_gb_s"]),
              (None, None), "replayed simulated AMD bandwidth fields stay null")

        seek = json.loads(command([
            s.bin["isgctl"], "--socket", absent_sock, "--json", "record", "replay",
            str(path), "--position-ns", str(replay["duration_ns"]),
        ]))
        equal(seek["version"], 2, "offline v2 seek version")
        equal(seek["control"], dict(position_ns=replay["duration_ns"], paused=True),
              "offline v2 seek control")
        equal(seek["gpu_observations"], replay["gpu_observations"],
              "offline v2 seek gpu_observations")
        equal(seek["stress_runs"], replay["stress_runs"], "offline v2 seek stress_runs")

        human = command([
            s.bin["isgctl"], "--socket", absent_sock, "record", "replay", str(path),
        ])
        for column in ("VRAM (GiB/s)", "INTERCONNECT (GB/s)"):
            if column not in human:
                raise AssertionError("offline v2 human replay missing {}".format(column))


def sim_amdgpu_faults():
    with rig() as s:
        baseline = s.observe()["writes"]
        inv = rpc(s, "gpu.inventory", {"device": AMD, "require_sim": True})
        initial_binding = inv["devices"][0]["binding"]
        initial_state = rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True})

        equal(s.inject("amd_scenario", bdf=AMD, scenario="overdrive_clamp")["injected"], True,
              "overdrive_clamp injected")
        clamped_state = rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True})
        equal(clamped_state["capabilities"]["core_max_mhz"]["max"], 2200,
              "overdrive_clamp tightened core_max_mhz")
        equal(clamped_state["capabilities"]["voltage_offset_mv"]["min"], -100,
              "overdrive_clamp tightened voltage_offset_mv")
        equal(clamped_state["tuning"]["core_max_mhz"], 2200,
              "overdrive_clamp snapped stored core_max_mhz")
        candidate = dict(clamped_state["tuning"], voltage_offset_mv=-125, core_max_mhz=2123)
        strict_err = rpc(
            s, "amd.tuning.write",
            {"binding": initial_binding, "require_sim": True, "tuning": candidate},
            failure=True,
        )
        equal(strict_err["code"], -32602, "overdrive_clamp strict write rejection")
        clamped_reply = rpc(
            s, "amd.tuning.write",
            {"binding": initial_binding, "require_sim": True, "tuning": candidate, "clamp": True},
        )
        equal(clamped_reply["tuning"]["voltage_offset_mv"], -100,
              "overdrive_clamp clamped voltage_offset_mv")
        equal(clamped_reply["tuning"]["core_max_mhz"], 2100,
              "overdrive_clamp clamped core_max_mhz")

        equal(s.inject("amd_scenario", bdf=AMD, scenario="read_unsupported")["injected"], True,
              "read_unsupported injected")
        read_err = rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True},
                       failure=True)
        equal(read_err["code"], -32004, "read_unsupported returns -32004")
        obs_under_fault = observations(s, AMD)["devices"][0]["readings"]
        by_metric = {r["key"]["metric"]: r for r in obs_under_fault}
        equal(by_metric["gpu_utilization"]["status"], "ok",
              "read_unsupported keeps sensor telemetry readable")
        equal((by_metric["configured_voltage_offset"]["status"],
               by_metric["configured_voltage_offset"]["value"]),
              ("unsupported", None), "read_unsupported marks overdrive readings unsupported")

        equal(s.inject("amd_scenario", bdf=AMD, scenario="write_unsupported")["injected"], True,
              "write_unsupported injected")
        readable = rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True})
        write_err = rpc(
            s, "amd.tuning.write",
            {"binding": initial_binding, "require_sim": True, "tuning": readable["tuning"]},
            failure=True,
        )
        equal(write_err["code"], -32004, "write_unsupported returns -32004")

        equal(s.inject("amd_scenario", bdf=AMD, scenario="device_loss")["injected"], True,
              "device_loss injected")
        lost_inv = rpc(s, "gpu.inventory", {"require_sim": True})
        if any(item["binding"]["bdf"] == AMD for item in lost_inv["devices"]):
            raise AssertionError("device_loss failed to omit simulated AMD from gpu.inventory")
        equal(rpc(s, "gpu.inventory", {"device": AMD, "require_sim": True}, failure=True)["code"],
              -32005, "device_loss scoped inventory -32005")
        equal(rpc(s, "gpu.observations", {"device": AMD, "require_sim": True}, failure=True)["code"],
              -32005, "device_loss scoped observations -32005")
        equal(rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True},
                  failure=True)["code"], -32005, "device_loss amd.tuning.read -32005")

        equal(s.inject("amd_scenario", bdf=AMD, scenario="generation_change")["injected"], True,
              "generation_change injected")
        equal(rpc(s, "amd.tuning.read", {"binding": initial_binding, "require_sim": True},
                  failure=True)["code"], -32010, "generation_change rejects stale binding -32010")
        fresh_inv = rpc(s, "gpu.inventory", {"device": AMD, "require_sim": True})
        fresh_binding = fresh_inv["devices"][0]["binding"]
        if fresh_binding["generation"] <= initial_binding["generation"]:
            raise AssertionError("generation_change did not advance binding generation")
        fresh_state = rpc(s, "amd.tuning.read", {"binding": fresh_binding, "require_sim": True})
        equal(fresh_state["binding"], fresh_binding, "generation_change fresh binding succeeds")

        equal(s.inject("amd_scenario", bdf=AMD, scenario="reset")["injected"], True,
              "reset injected")
        reset_inv = rpc(s, "gpu.inventory", {"device": AMD, "require_sim": True})
        reset_binding = reset_inv["devices"][0]["binding"]
        reset_state = rpc(s, "amd.tuning.read", {"binding": reset_binding, "require_sim": True})
        equal(reset_state["capabilities"], initial_state["capabilities"],
              "reset restored default AMD capabilities")
        equal(reset_state["tuning"], initial_state["tuning"],
              "reset restored default AMD tuning")
        probe = dict(reset_state["tuning"], voltage_offset_mv=-10)
        equal(rpc(s, "amd.tuning.write",
                  {"binding": reset_binding, "require_sim": True, "tuning": probe})["tuning"],
              probe, "reset restored AMD writability")
        equal(rpc(s, "amd.tuning.write",
                  {"binding": reset_binding, "require_sim": True,
                   "tuning": reset_state["tuning"]})["tuning"],
              reset_state["tuning"], "reset restored clean default state")
        equal(s.observe()["writes"], baseline,
              "sim-amdgpu faults did not touch simulated NVIDIA hardware")


def _monitor_ctl(s, *args, rc=0, timeout=60):
    nobody = pwd.getpwnam("nobody")
    if nobody.pw_uid == 0 or nobody.pw_gid == 0:
        raise AssertionError("expected non-root nobody account for monitor check")
    argv = [s.bin["isgctl"], "--socket", s.socket, "--json"] + list(args)
    setpriv = shutil.which("setpriv")
    if setpriv:
        prefix = [
            setpriv,
            "--reuid", str(nobody.pw_uid),
            "--regid", str(nobody.pw_gid),
            "--clear-groups",
            "--no-new-privs",
            "--",
        ]
        return json.loads(command(prefix + argv, rc=rc, timeout=timeout))

    def drop_privileges():
        os.setgroups([])
        os.setgid(nobody.pw_gid)
        os.setuid(nobody.pw_uid)

    proc = subprocess.run(
        [str(v) for v in argv],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        encoding="utf-8",
        timeout=timeout,
        preexec_fn=drop_privileges,
    )
    if proc.returncode != rc:
        raise AssertionError("{} returned {}, expected {}\n{}\n{}".format(
            argv, proc.returncode, rc, proc.stdout[-4000:], proc.stderr[-4000:]))
    return json.loads(proc.stdout.strip())


def accept_amd_v04_and_monitor_readonly():
    with rig() as s:
        baseline = s.observe()["writes"]
        inv = rpc(s, "gpu.inventory", {"require_sim": True})
        private_ids = [A, B, AMD, "SIM-AMD-7E00", "/run", "/sys", "sim-amdgpu"]
        for item in inv["devices"]:
            if item["binding"].get("uuid"):
                private_ids.append(item["binding"]["uuid"])

        # Full 7-step amd_v04 acceptance on simulated AMD with --stress-timeout-ms:
        # step 4 refuses a false pass ("simulated_amd_write_enabled") without writing,
        # while steps 5-6 execute live stress_vram + stress_interconnect via --stdio-sim.
        amd_full = s.ctl(
            "accept", "--sim", "--device", AMD, "--stress-timeout-ms", "45000",
            rc=1, timeout=90,
        )
        equal(amd_full["version"], 1, "amd_v04 report version")
        equal(amd_full["mode"], "sim", "amd_v04 report mode")
        equal(amd_full["profile"], "amd_v04", "amd_v04 profile")
        equal(amd_full["reversible_trial_secs"], 0, "amd_v04 trial seconds")
        equal(amd_full["passed"], False, "amd_v04 refuses false pass when sim AMD write enabled")
        equal([step["step"] for step in amd_full["steps"]],
              ["connection", "gpu_inventory", "gpu_observations",
               "amd_tuning_read", "amd_write_rejection",
               "stress_vram", "stress_interconnect"],
              "amd_v04 seven-step layout")
        equal([(step["outcome"], step["reason"]) for step in amd_full["steps"]],
              [("passed", "mode_verified"),
               ("passed", "device_binding_verified"),
               ("passed", "telemetry_observed"),
               ("passed", "tuning_read_verified"),
               ("unsupported", "simulated_amd_write_enabled"),
               ("passed", "vram_workload_verified"),
               ("passed", "interconnect_workload_verified")],
              "amd_v04 seven-step outcomes and reasons")
        full_serialized = json.dumps(amd_full, sort_keys=True)
        for private in private_ids:
            if private in full_serialized:
                raise AssertionError("amd_v04 acceptance leaked " + private)
        equal(s.observe()["writes"], baseline, "amd_v04 acceptance made zero hardware writes")

        # Non-admin monitor peer running accept --sim --readonly --device AMD:
        # all 5 v04_readonly steps pass with monitor_write_denied (-32003).
        os.chmod(str(s.base), 0o755)
        if os.geteuid() == 0:
            mon_who = _monitor_ctl(s, "whoami")
            equal(mon_who, dict(effective_role="monitor", sim_mode=True, can_write=False),
                  "unprivileged monitor peer identity")
            mon_amd = _monitor_ctl(s, "accept", "--sim", "--readonly", "--device", AMD, rc=0)
            equal(mon_amd["version"], 1, "monitor readonly AMD version")
            equal(mon_amd["mode"], "sim", "monitor readonly AMD mode")
            equal(mon_amd["profile"], "v04_readonly", "monitor readonly AMD profile")
            equal(mon_amd["reversible_trial_secs"], 0, "monitor readonly AMD trial seconds")
            equal(mon_amd["passed"], True, "monitor readonly AMD verdict")
            equal([step["step"] for step in mon_amd["steps"]],
                  ["connection", "gpu_inventory", "gpu_observations",
                   "amd_tuning_read", "amd_write_rejection"],
                  "monitor readonly AMD five-step layout")
            equal([(step["outcome"], step["reason"]) for step in mon_amd["steps"]],
                  [("passed", "mode_verified"),
                   ("passed", "device_binding_verified"),
                   ("passed", "telemetry_observed"),
                   ("passed", "tuning_read_verified"),
                   ("passed", "monitor_write_denied")],
                  "monitor readonly AMD all five steps passed")
            mon_serialized = json.dumps(mon_amd, sort_keys=True)
            for private in private_ids:
                if private in mon_serialized:
                    raise AssertionError("monitor readonly AMD acceptance leaked " + private)
        equal(s.observe()["writes"], baseline, "monitor readonly AMD acceptance made zero writes")


def cli_v05_typed_sim_status_and_v2_export():
    with rig() as s:
        baseline = s.observe()["writes"]
        # 1. telemetry gpu human table exposes TIME BASIS and SEQ columns.
        amd_table = command([s.bin["isgctl"], "--socket", s.socket, "--sim",
                             "telemetry", "gpu", "--device", AMD])
        for token in ("TIME BASIS", "SEQ", "MONOTONIC ns", "TTL ns", "direct_read"):
            if token not in amd_table:
                raise AssertionError("telemetry gpu AMD table missing {}".format(token))
        nv_table = command([s.bin["isgctl"], "--socket", s.socket, "--sim",
                            "telemetry", "gpu", "--device", A])
        for token in ("TIME BASIS", "SEQ"):
            if token not in nv_table:
                raise AssertionError("telemetry gpu NVIDIA table missing {}".format(token))

        # 2. Typed sim-inject flags on simulated AMD (0000:7e:00.0).
        initial_amd = s.ctl("--sim", "amd-tuning", "read", "--device", AMD)
        equal(s.ctl("sim-inject", "--device", AMD, "--amd-scenario", "overdrive_clamp")["injected"],
              True, "typed --amd-scenario overdrive_clamp")
        clamped_amd = s.ctl("--sim", "amd-tuning", "read", "--device", AMD)
        equal(clamped_amd["capabilities"]["core_max_mhz"]["max"], 2200,
              "typed overdrive_clamp core_max_mhz")
        equal(clamped_amd["capabilities"]["voltage_offset_mv"]["min"], -100,
              "typed overdrive_clamp voltage_offset_mv")

        equal(s.ctl("sim-inject", "--device", AMD, "--amd-scenario", "reset")["injected"],
              True, "typed --amd-scenario reset")
        equal(s.ctl("--sim", "amd-tuning", "read", "--device", AMD)["capabilities"],
              initial_amd["capabilities"], "typed reset restored AMD capabilities")

        equal(s.ctl("sim-inject", "--device", AMD, "--amd-write-fault", "unsupported")["injected"],
              True, "typed --amd-write-fault unsupported")
        write_err = s.ctl(
            "--sim", "amd-tuning", "write", "--device", AMD,
            "--tuning", json.dumps(initial_amd["tuning"]),
            rc=1,
        )
        equal(write_err["error"]["code"], -32004, "typed --amd-write-fault rejects write -32004")

        equal(s.ctl("sim-inject", "--device", AMD, "--clear-faults")["injected"],
              True, "typed --clear-faults")
        probe_tuning = dict(initial_amd["tuning"], voltage_offset_mv=-10)
        equal(s.ctl("--sim", "amd-tuning", "write", "--device", AMD,
                    "--tuning", json.dumps(probe_tuning))["tuning"],
              probe_tuning, "typed --clear-faults restored AMD writeability")
        equal(s.ctl("--sim", "amd-tuning", "write", "--device", AMD,
                    "--tuning", json.dumps(initial_amd["tuning"]))["tuning"],
              initial_amd["tuning"], "restored initial AMD tuning")
        equal(s.observe()["writes"], baseline, "typed AMD sim-inject made zero NVIDIA writes")

        # 3. isgctl watchdog-status --device A (JSON + text across idle/active/expired).
        wd_idle = s.ctl("watchdog-status", "--device", A)
        equal((wd_idle["device"], wd_idle["transaction"], wd_idle["remaining_ms"]),
              (A, None, None), "idle watchdog-status")
        wd_text = command([s.bin["isgctl"], "--socket", s.socket, "watchdog-status", "--device", A])
        if A not in wd_text:
            raise AssertionError("watchdog-status text missing device " + A)
        trial = s.apply("v05-cli-wd", "--timeout-s", "10", "--power-mw", "220000")
        equal(trial["pending_confirmation"], True, "watchdog-status test trial armed")
        wd_active = s.ctl("watchdog-status", "--device", A)
        equal((wd_active["device"], wd_active["transaction"], wd_active["phase"]),
              (A, "v05-cli-wd", "pending"), "active watchdog-status")
        if wd_active["remaining_ms"] is None or not 0 < wd_active["remaining_ms"] <= 10000:
            raise AssertionError("unexpected watchdog remaining_ms: {!r}".format(wd_active))
        s.inject("advance", ms=10000)
        wd_after = s.ctl("watchdog-status", "--device", A)
        equal((wd_after["transaction"], wd_after["remaining_ms"]),
              (None, None), "expired watchdog-status cleared")

        # 4. isgctl profile status --device A (JSON + text across maintenance toggle).
        ps_idle = s.ctl("profile", "status", "--device", A)
        equal((ps_idle["device"], ps_idle["startup_profile"],
               ps_idle["maintenance"], ps_idle["pending_transaction"]),
              (A, None, False, None), "idle profile status")
        ps_text = command([s.bin["isgctl"], "--socket", s.socket, "profile", "status", "--device", A])
        if A not in ps_text:
            raise AssertionError("profile status text missing device " + A)
        s.ctl("profile", "maintenance", "--device", A, "--enabled", "true")
        equal(s.ctl("profile", "status", "--device", A)["maintenance"], True,
              "profile status reflects maintenance enabled")
        s.ctl("profile", "maintenance", "--device", A, "--enabled", "false")
        equal(s.ctl("profile", "status", "--device", A)["maintenance"], False,
              "profile status reflects maintenance disabled")

        # Readonly accept rejects --stress-timeout-ms pre-IO (clap conflict exit 2).
        command([s.bin["isgctl"], "--socket", s.socket,
                 "accept", "--sim", "--readonly", "--stress-timeout-ms", "5000"], rc=2)

        # 5. Live v2 recording + offline record replay --export json & --export prometheus.
        rec = s.ctl("record", "start", "--format", "v2",
                    "--max-duration-secs", "120", "--max-bytes", "4194304")
        equal((rec["active"], rec["version"]), (True, 2), "v2 export recording started")
        s.inject("advance", ms=10)
        nv_job = stress(s, "start", "--device", A, "--workload", "vram",
                        "--expected-min-work", "4097", "--timeout-ms", "30000", "--seed", "31")
        nv_done = terminal(s, nv_job)
        equal((nv_done["termination_reason"], nv_done["passed"], nv_done["data_errors"]),
              ("completed", True, 0), "v2 export recorded VRAM stress")
        path = s.base / "v2-export.jsonl"
        receipt = s.ctl("record", "stop", "--output", str(path))
        equal((receipt["active"], receipt["version"]), (False, 2), "v2 export recording stopped")

        stop(s.daemon)
        stop(s.sim)
        equal(s.daemon.returncode, 0, "daemon clean shutdown before v2 export replay")
        if s.sim.returncode not in (0, -signal.SIGTERM):
            raise AssertionError("unexpected simulator exit code: {}".format(s.sim.returncode))

        absent_sock = str(s.base / "v2-export-absent.sock")
        exp_json = json.loads(command([
            s.bin["isgctl"], "--socket", absent_sock, "record", "replay", str(path), "--export", "json",
        ]))
        equal(exp_json["version"], 2, "v2 export json version")
        if exp_json["cursor_mono_ns"] is None:
            raise AssertionError("v2 export json missing cursor_mono_ns")
        if exp_json["frame"] is None:
            raise AssertionError("v2 export json missing telemetry frame")
        obs_exp = exp_json["gpu_observations"]
        if not obs_exp or obs_exp["simulated"] is not True:
            raise AssertionError("v2 export json missing simulated gpu_observations")
        bdfs = {d["binding"]["bdf"]: d for d in obs_exp["devices"]}
        if A not in bdfs or AMD not in bdfs:
            raise AssertionError("v2 export json missing NVIDIA or AMD devices")
        if not any("fresh" in r for r in bdfs[AMD]["readings"]):
            raise AssertionError("v2 export json AMD readings missing fresh boolean")
        runs_exp = {r["status"]["run_id"]: r for r in exp_json["stress_runs"]}
        if nv_done["run_id"] not in runs_exp:
            raise AssertionError("v2 export json missing recorded stress run")
        equal(runs_exp[nv_done["run_id"]]["status"]["passed"], True, "v2 export json stress passed")

        exp_prom = command([
            s.bin["isgctl"], "--socket", absent_sock, "record", "replay", str(path), "--export", "prometheus",
        ])
        for metric in (
            "isg_telemetry_fresh",
            "isg_gpu_observation_fresh",
            "isg_stress_passed",
            "isg_stress_completed_work",
            "isg_stress_expected_min_work",
            "isg_stress_data_errors",
            "isg_stress_gap_after",
        ):
            if metric not in exp_prom:
                raise AssertionError("v2 export prometheus missing " + metric)
        for bw_metric in ("isg_stress_vram_gib_s", "isg_stress_interconnect_gb_s"):
            if bw_metric in exp_prom:
                raise AssertionError("v2 export prometheus fabricated " + bw_metric)

        exp_prom_json = json.loads(command([
            s.bin["isgctl"], "--socket", absent_sock, "--json",
            "record", "replay", str(path), "--export", "prometheus",
        ]))
        equal(exp_prom_json["format"], "prometheus", "v2 export prometheus JSON format")
        equal(exp_prom_json["metrics"].strip(), exp_prom,
              "v2 export prometheus JSON wrapper matches text output")


def previous_client():
    image = Path(os.environ["ISG_V03_CTL"])
    expected = "30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c"
    equal(hashlib.sha256(image.read_bytes()).hexdigest(), expected, "official v0.3.0 client")
    equal(command([image, "--version"]).split()[-1], "0.3.0", "previous client version")
    with rig() as s:
        prefix = [image, "--socket", s.socket, "--json"]
        caps = json.loads(command(prefix + ["probe-caps"]))
        equal(caps["mode"], "sim", "old probe/new daemon")
        result = json.loads(command(prefix + ["status", "--device", A]))
        if not result:
            raise AssertionError("old status/new daemon returned no state")


def previous_v04_client():
    image = Path(os.environ["ISG_V04_CTL"])
    expected = "20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742"
    equal(hashlib.sha256(image.read_bytes()).hexdigest(), expected, "official v0.4.0 client")
    equal(command([image, "--version"]).split()[-1], "0.4.0", "previous v0.4.0 client version")
    with rig() as s:
        prefix = [image, "--socket", s.socket, "--json"]
        before = s.observe()
        who = json.loads(command(prefix + ["whoami"]))
        equal(who["sim_mode"], True, "v0.4.0 whoami/new daemon")
        caps = json.loads(command(prefix + ["probe-caps"]))
        equal(caps["mode"], "sim", "v0.4.0 probe-caps/new daemon")
        result = json.loads(command(prefix + ["status", "--device", A]))
        if not result:
            raise AssertionError("v0.4.0 status/new daemon returned no state")
        obs = json.loads(command(prefix + ["--sim", "telemetry", "gpu"]))
        equal(obs["simulated"], True, "v0.4.0 telemetry gpu mode")
        bound = {item["binding"]["bdf"]: item for item in obs["devices"]}
        equal(len(bound), len(obs["devices"]), "v0.4.0 unique GPU addresses")
        equal(bound[A]["binding"]["vendor"], "nvidia", "v0.4.0 NVIDIA observation")
        equal(bound[AMD]["binding"]["vendor"], "amd", "v0.4.0 AMD observation")
        scoped = json.loads(command(prefix + ["--sim", "telemetry", "gpu", "--device", AMD]))
        equal(scoped["simulated"], True, "v0.4.0 scoped telemetry mode")
        equal([item["binding"] for item in scoped["devices"]], [bound[AMD]["binding"]],
              "v0.4.0 scoped BDF filter")
        if not scoped["devices"][0]["readings"]:
            raise AssertionError("v0.4.0 scoped observation returned no readings")
        job = json.loads(command(prefix + [
            "--sim", "stress", "start", "--device", A, "--workload", "vram",
            "--expected-min-work", "4097", "--timeout-ms", "30000", "--seed", "17",
        ]))
        equal(job["binding"]["bdf"], A, "v0.4.0 stress start binding")

        def finished():
            record = json.loads(command(prefix + [
                "--sim", "stress", "status", "--device", A, "--run-id", str(job["run_id"]),
            ]))
            equal(record["binding"], job["binding"], "v0.4.0 stress status binding")
            equal(record["run_id"], job["run_id"], "v0.4.0 stress status identity")
            return record if record["termination_reason"] is not None else None

        done = until(finished, "v0.4.0 stress completion", timeout=45, live=s.daemon)
        equal(done["simulated"], True, "v0.4.0 stress synthetic mode")
        equal(done["termination_reason"], "completed", "v0.4.0 stress completed reason")
        equal(done["data_errors"], 0, "v0.4.0 stress zero errors")
        equal(done["passed"], True, "v0.4.0 stress passed verdict")
        equal(s.observe()["writes"], before["writes"],
              "v0.4.0 read-only telemetry and stress made zero writes")

        report = json.loads(command(prefix + [
            "accept", "--sim", "--reversible-trial-secs", "15",
        ], timeout=90))
        equal(report["version"], 1, "v0.4.0 accept report version")
        equal(report["mode"], "sim", "v0.4.0 accept report mode")
        equal("profile" in report, False, "v0.4.0 accept omits profile field")
        equal(report["reversible_trial_secs"], 15, "v0.4.0 accept trial seconds")
        equal(report["passed"], True, "v0.4.0 accept passed")
        equal([step["step"] for step in report["steps"]],
              ["connection", "probe_caps", "baseline", "trial_write_readback",
               "watchdog_rollback", "external_fan_ownership"],
              "v0.4.0 accept six-step layout")
        equal([step["outcome"] for step in report["steps"]], ["passed"] * 6,
              "v0.4.0 accept all steps passed")
        after = s.observe()
        equal(card(after)["power_limit_mw"], card(before)["power_limit_mw"],
              "v0.4.0 accept restored simulated power limit")


if __name__ == "__main__":
    cases = [("gpu-bound-observations", inventory), ("completed-workloads", completed_workloads),
             ("partial-cancel-zero-errors", early_cancel),
             ("disconnect-mid-run-completes", disconnect_mid_run_completes),
             ("accept-sim-readonly-and-amd-routing", accept_sim_readonly_and_amd_routing),
             ("bound-tuning-contracts", tuning),
             ("cli-v04-inventory-and-tuning", cli_inventory_and_tuning),
             ("v2-recording-and-offline-replay", v2_recording_and_offline_replay),
             ("sim-amdgpu-faults", sim_amdgpu_faults),
             ("accept-amd-v04-and-monitor-readonly", accept_amd_v04_and_monitor_readonly),
             ("cli-v05-typed-sim-status-and-v2-export", cli_v05_typed_sim_status_and_v2_export)]
    if "ISG_V03_CTL" in os.environ:
        cases.append(("released-v03-client", previous_client))
    if "ISG_V04_CTL" in os.environ:
        cases.append(("released-v04-client", previous_v04_client))
    sys.exit(suite("v04-e2e", cases))
