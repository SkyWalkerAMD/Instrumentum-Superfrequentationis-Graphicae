# Operating the v0.4 GPU daemon

`isgd` serves local clients on `/run/isg/isgd.sock` by default. `isgctl --json whoami` reports `sim_mode` and `can_write` for the current connection. Point `ISG_SOCKET` at the public control socket when using a private simulator. Add `--sim` to telemetry and stress commands to require a simulated daemon. [Isolated simulator example](examples/sim-v04.sh)

## Find a GPU and read its sensors

```sh
isgctl --json whoami
isgctl --sim telemetry gpu
```

Choose a full PCI address (BDF) from that list. The command below uses an example address. Verify it appears in your inventory before using it.

```sh
BDF=0000:01:00.0
isgctl --sim --json telemetry gpu --device "$BDF"
```

For RPC clients, `gpu.inventory` returns the provider and binding for each GPU with empty `readings`, skipping sensor and DRM connector reads. Send `gpu.observations` for each listed BDF on the same connection and check the returned mode and full binding against the inventory. Physical observations also include read-only DRM connector count, connection and enablement status when available. The CLI uses the inventory and per-BDF sequence when a combined observation exceeds the 64 KiB public frame limit. A successful inventory with `devices: []` means no GPUs were visible. A request for a disappeared BDF reports device loss.

The binding contains `vendor`, `bdf`, `generation` and an optional `uuid`. Rediscover it after a daemon restart or hardware replacement. AMD sysfs observations remain available when NVML is unavailable. For each reading, inspect its source, unit, `status`, monotonic collection time and TTL. An `ok` value of zero is a measurement. A null value indicates a missing measurement.

## Access and tuning

| RPC | Required access and scope |
| --- | --- |
| `gpu.inventory`, `gpu.observations`, `stress.status` | Read access to the control socket. Status also requires the run ID and its current binding. |
| `stress.start`, `stress.cancel` | Root or a member of `isg-admin`, verified from the Unix peer credentials. The daemon checks the binding and requested mode on both calls. |
| `vf.read`, `vf.write` | NVIDIA binding. Reads require read access. Writes require the same write credentials, a writable GPU and no scanner or trial reservation on that card. The simulator supports the exact graphics V/F point table. The physical adapter reports this operation as unsupported. |
| `amd.tuning.read`, `amd.tuning.write` | AMD binding. Reads require read access. A complete physical tuning result requires verified absolute core minimum and maximum clocks, a signed voltage offset with known units, and five fan anchors. Use `gpu.observations` for individually available values. Writes require the same write credentials. The simulator validates the whole candidate against the card's capabilities. Physical writes report unsupported. |

`isgd --vf-cache-ms 2000` sets the maximum age of a cached NVIDIA Current table to the default two seconds. Set `--vf-cache-ms 0` to fetch every time. Base reads and write verification fetch fresh data. Inspect `cached`, `cache_age_ms` and `sampled_at_ns` on a read. [NVIDIA V/F tables](V04-NVIDIA.md) · [AMD tuning](V04-AMD.md)

## Start, observe and cancel independent stress

Standalone stress uses a one-job compute worker. It exercises VRAM or the host–device interconnect without changing clocks, power limits, fan settings or V/F tables. Its availability is independent of OC scanner support. With a verified simulator BDF and `can_write` set, run the following in the same shell.

```sh
start=$(isgctl --sim --json stress start --device "$BDF" --workload vram \
    --expected-min-work 65536 --timeout-ms 10000 --seed 7)
run_id=$(printf '%s\n' "$start" | python3 -c 'import json, sys; print(json.load(sys.stdin)["run_id"])')
isgctl --sim --json stress status --device "$BDF" --run-id "$run_id"
```

Keep the full decimal `run_id`. It can exceed the exact integer range of a JavaScript `Number`. Closing the CLI leaves the run under daemon supervision. To stop it, use the same binding and ID.

```sh
isgctl --sim --json stress cancel --device "$BDF" --run-id "$run_id"
isgctl --sim --json stress status --device "$BDF" --run-id "$run_id"
```

| Status or response | Operator action |
| --- | --- |
| `termination_reason` is null | Poll `stress status`. The daemon can still be waiting for worker exit after receiving the final work counters. |
| `completed` and `passed` is true | Record the result. The daemon received matching worker evidence, verified a positive minimum was reached with zero mismatches, and confirmed successful worker exit. `completed_work` counts individually compared 32-bit results. |
| A nonpassing reason such as `cancelled` or `timed_out` | Save the first terminal reason and partial counters. They remain fixed while the daemon finishes cleanup. A later cancel returns the existing result. |
| A new start reports that a worker still owns the PCI device | Allow cleanup to finish, then retry the start. Even a replacement at the same BDF must wait. Status has no separate cleanup flag. |

The in-memory registry holds at most 64 runs across all GPUs. When full, an accepted new start evicts the oldest entry with confirmed cleanup. If every slot is still owned, the start reports a conflict. Save needed results before eviction or daemon restart. An evicted run returns a stale-run error.

## Worker identification and diagnosis

Simulation launches the protected `isg-compute-worker --stdio-sim` executable on inherited pipes. An installed daemon at `/usr/sbin/isgd` or `/usr/bin/isgd` uses `/usr/libexec/isg/isg-compute-worker`. A development build uses the sibling executable. A ready simulated run reports `simulated: true`, `backend: "simulator"` and null bandwidth. The separate `--self-check-vulkan-software` invocation exercises a software Vulkan implementation. [Compute worker](V04-COMPUTE-WORKER.md)

On hardware, `isgd` connects to the fixed root-owned `/run/isg-compute/worker.sock` (0600). Each connection activates one `isg-compute@.service` instance under the dedicated `isg-compute` UID. The worker supplies a typed `hello`. The daemon checks the kernel-supplied sender credentials, systemd `MainPID` and service cgroup membership, then sends its own `hello` and checks the worker's second `hello` from the same PID. Only then does it send `start`. The worker independently matches the Vulkan GPU to the binding before signalling readiness as `vulkan_hardware`. [Packaged units and render-device access](V04-PACKAGING.md)

After a cooperative stop and bounded grace period, the broker can request `StopUnit` for the verified instance and signal the main process via its pidfd when available. It checks that the pinned cgroup is empty before releasing the BDF. A successful hardware result also requires a normal zero exit and systemd success. A worker-side watchdog bounds driver teardown even if the broker disappears. It gives the worker up to one second to exit after the private control stream ends or the job deadline passes. For physical startup problems, inspect the installed service and socket.

```sh
systemctl status isgd.service isg-compute.socket
journalctl -b -u isgd.service -u 'isg-compute@*.service'
```

`unsupported` can indicate an unavailable socket, worker account, or matching Vulkan device. `timed_out` records an expired deadline. `worker_exit` reports missing completion evidence or an unexpected worker exit. A GPU hang or driver reset requires independent evidence. `device_lost` can follow binding loss or a Vulkan device-lost result, and `out_of_memory` can follow an allocation failure.
