"""Exercise v0.4 through installed clients and isolated simulator processes."""
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import sys

from support import A, B, card, command, equal, rig, suite, until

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
             ("bound-tuning-contracts", tuning)]
    if "ISG_V03_CTL" in os.environ:
        cases.append(("released-v03-client", previous_client))
    if "ISG_V04_CTL" in os.environ:
        cases.append(("released-v04-client", previous_v04_client))
    sys.exit(suite("v04-e2e", cases))
