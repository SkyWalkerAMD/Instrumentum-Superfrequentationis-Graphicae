# v0.4 compute worker

`isg-compute-worker` runs one GPU stress job per process. Operators start, inspect and cancel jobs through `isgctl`. Set `BDF` to a PCI address from the inventory and `RUN_ID` to the `run_id` returned by `stress start`. Closing the public CLI leaves the job running. Use `stress cancel` to stop an active run.

```sh
isgctl --json telemetry gpu
isgctl --json stress start --device "$BDF" --workload vram --expected-min-work 65539 --timeout-ms 5000 --seed 7
isgctl --json stress status --device "$BDF" --run-id "$RUN_ID"
isgctl --json stress cancel --device "$BDF" --run-id "$RUN_ID"
```

Add `--sim` before the subcommand to require the simulator, including during inventory, status and cancellation. For runs that permit either daemon mode, check the reported `backend` and `simulated` fields. `interconnect` selects the second workload.

| Worker invocation | Device and transport | Result |
| --- | --- | --- |
| `--systemd-socket` | Linux socket activation, physical AMD or NVIDIA GPU | `vulkan_hardware` after device identity and initialization checks |
| `--stdio-sim` or `--stdio --sim` | Broker pipes, deterministic in-process simulation | `simulator`, with cumulative progress and null bandwidth fields |
| `--self-check-vulkan-software` | Standalone, exactly one Vulkan 1.1 device of type `VK_PHYSICAL_DEVICE_TYPE_CPU` | Software Vulkan dispatch and readback check |

## Private connection and identity

The hardware broker connects to `/run/isg-compute/worker.sock`. The worker checks that `LISTEN_PID` names its own process, `LISTEN_FDS` is `1`, and file descriptor 3 is a connected Unix stream with a root peer according to `SO_PEERCRED`. The following handshake and complete `Start` share one two-second deadline. Each `Hello` is `WorkerHandshake::Hello`, encoded as `{"type":"hello"}` followed by LF.

| Order | Sender | Frame |
| --- | --- | --- |
| 1 | Worker | `Hello` |
| 2 | Broker | `Hello` |
| 3 | Worker | `Hello` |
| 4 | Broker | `Start` with `run_id` and `plan` |

The broker can check the sender credentials on both worker greetings. The stdio simulator starts directly with `Start`. Both transports use typed UTF-8 JSON Lines, at most 65,536 bytes per frame including LF. Normal event order is `ready`, cumulative `progress` as batches are compared, then one `final`. A setup failure can emit `final` before `ready`. An incomplete write ends the stream. The broker keeps its control channel open and can send one `cancel` for the same nonzero run ID and whole binding. A second `start` or a cancellation for a different job yields `protocol_error` when read as a control message.

The binding carries the PCI domain, bus, device and function (BDF), vendor, daemon-issued generation and optional UUID. Before dispatch, the physical path requires exactly one integrated or discrete GPU with the requested vendor and BDF. The worker reads the BDF from `VK_EXT_pci_bus_info` or resolves a render device reported by `VK_EXT_physical_device_drm` through `/sys/dev/char/<major>:<minor>/device` to its PCI parent. At least one address source must resolve and all resolved addresses must agree. A supplied UUID must match the nonzero Vulkan device UUID in canonical hyphenated form, case-insensitively, with an optional `GPU-` prefix. Missing or ambiguous device identity yields `unsupported`. Each event echoes the original binding, including its generation.

## Work, allocation and bandwidth

`expected_min_work` accepts 1 through 1,073,741,824 output words. `timeout_ms` accepts 1 through 3,600,000. The worker validates the plan before allocation. Vulkan batches contain up to 65,536 words, further limited by `maxStorageBufferRange`. Four reusable buffers hold the host-visible upload and readback and the device-local source and destination. The worker charges all four Vulkan allocation requirements, including alignment, against an 8 MiB total and a one-eighth limit per heap. If the driver reports a memory budget, the heap allowance also accounts for current usage and leaves a reserve of the smaller of 64 MiB and one eighth of that budget. The simulator uses two buffers of up to 4,096 words each and a 10 ms delay per batch to make cancellation observable.

Each input word derives from the seed and its absolute word index. After the fence signals, the worker invalidates noncoherent readback memory and compares every output with a CPU reference that regenerates the input independently.

| Workload | Shader and independent check | Published rate |
| --- | --- | --- |
| `vram` | The shader complements the input at the same index. The CPU checks `UINT32_MAX - input`. | `vram_gib_s` counts 4 bytes read and 4 written per word, divided by the accumulated device timestamp interval around the dispatches, in GiB/s (2³⁰ bytes/s). |
| `interconnect` | Each output takes the next input, wrapping inside the batch, and adds the destination index XOR `0x85ebca6b` modulo 2³². The CPU follows each source to its destination and subtracts the index-dependent bias. | `interconnect_gb_s` counts 4 bytes uploaded and 4 downloaded per word, divided by the accumulated host round-trip interval, in GB/s (10⁹ bytes/s). |

The host round trip begins at queue submission and ends after fence completion and readback invalidation, before CPU comparison. It includes the dispatch. `completed_work` counts compared words, including mismatches counted separately in `data_errors`. A bandwidth sample requires a completed run and a usable interval for every batch. Unavailable or ambiguous device timestamps, zero duration, and the inapplicable rate field yield `null`.

## Termination and cleanup

`passed` requires a `completed` termination reason, a positive requested minimum, `completed_work >= expected_min_work` and zero `data_errors`. Read this field in the terminal status to establish a result. A mismatch ends the job with `data_mismatch` after reporting the compared batch. Cancellation and timeout retain counts from previously compared batches. A Vulkan device-loss or out-of-memory error maps to `device_lost` or `out_of_memory`. The allocation policy can yield `insufficient_work`. A broken control pipe gives `worker_exit`, and an expired deadline gives `timed_out`. Diagnosing a GPU hang or driver reset requires separate evidence.

The worker observes cancellation and the job deadline before each submission and polls the fence in slices of at most 10 ms. Normal retirement permits resource reuse and ordered destruction of Vulkan handles, mappings and memory. If retirement is uncertain, the worker keeps submission resources alive, attempts to flush the terminal event on an intact connection, then calls `_exit` so the kernel can reclaim the process resources. The broker must confirm process exit before releasing the device for another job.

A separate watchdog covers blocking driver calls, terminal writes and teardown. After a control frame or broker EOF, the worker has one second to finish. The same grace applies at the plan deadline if the control connection remains open. Expiry terminates only the current worker process.

## Software Vulkan self-check

```sh
/usr/libexec/isg/isg-compute-worker --self-check-vulkan-software
```

From a source checkout, use `cargo run --locked -p isg-compute-worker -- --self-check-vulkan-software`. With a CPU Vulkan implementation installed, this command runs both workloads using 65,539 words each. Each workload exercises two dispatches, a full 65,536-word batch and a three-word tail, with a fence and independent CPU comparison for each. Its result describes the selected software implementation. Physical hardware qualification requires a separate run on the identified GPU.

Rocky Linux 8's Mesa 23.1.4 package requires an explicit software-driver opt-in. Scope it to the diagnostic process.

```sh
RH_SW_VULKAN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
  /usr/libexec/isg/isg-compute-worker --self-check-vulkan-software
```

## Shader reproduction

Normal builds embed the checked-in `stress.spv`. To reproduce it, copy the original `stress.comp` to a working directory and run these commands there with glslangValidator 15.1.0 and SPIRV-Tools 2025.1. [Shader source](../crates/isg-compute-worker/shaders/stress.comp) · [Embedded SPIR-V](../crates/isg-compute-worker/shaders/stress.spv)

```sh
glslangValidator -V --target-env vulkan1.1 -g0 -S comp -o stress.spv stress.comp
spirv-val --target-env vulkan1.1 stress.spv
sha256sum stress.comp stress.spv
wc -c < stress.spv
```

| File | SHA-256 |
| --- | --- |
| `stress.comp` | `5bd743cb630d54d5e06cb3564c567928e28fb92f002d7d4da3a11817274f1bd0` |
| `stress.spv` (1,776 bytes) | `a143ea2e63ad581ea573231e4631ea00693719d2f2366bdf0b5e234f604d4069` |
