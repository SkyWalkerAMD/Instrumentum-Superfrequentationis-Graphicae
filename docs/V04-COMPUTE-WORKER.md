# v0.4 compute worker

`isg-compute-worker` runs one GPU stress job per process. Operators start, inspect and cancel jobs through `isgctl`. Set `BDF` to a PCI address from the inventory and `RUN_ID` to the `run_id` returned by `stress start`. Closing the public CLI leaves the job running. Use `stress cancel` to stop an active run.

```sh
isgctl --json telemetry gpu
isgctl --json stress start --device "$BDF" --workload vram --expected-min-work 65539 --timeout-ms 5000 --seed 7
isgctl --json stress status --device "$BDF" --run-id "$RUN_ID"
isgctl --json stress cancel --device "$BDF" --run-id "$RUN_ID"
```

Add `--sim` before the subcommand to require the simulator, including during inventory, status and cancellation. For runs that permit either daemon mode, check the reported `backend` and `simulated` fields. `interconnect` selects the second workload. If the target GPU drops off the bus (`-32005`) or is replaced at the same PCI address during or after a run, pass `--binding <JSON|@FILE|->` (for example `--binding @job.json` saved from `stress start`) to `stress status` or `stress cancel` so `isgctl` verifies the daemon mode via `whoami` and retrieves preserved `device_lost` / `cancelled` receipts and partial `completed_work` without requiring live inventory enumeration.

| Worker invocation | Device and transport | Result |
| --- | --- | --- |
| `--systemd-socket` | Linux socket activation, physical AMD or NVIDIA GPU | `vulkan_hardware` after device identity and initialization checks |
| `--stdio-sim` or `--stdio --sim` | Broker pipes, deterministic in-process simulation | `simulator`, with cumulative progress and null bandwidth fields |
| `--self-check-vulkan-software` | Standalone, exactly one Vulkan 1.1 device of type `VK_PHYSICAL_DEVICE_TYPE_CPU` | Software Vulkan dispatch and readback check |

## Private connection and identity

Before connecting to `/run/isg-compute/worker.sock`, the hardware broker (`crates/isgd/src/stress_physical04.rs`) verifies via `symlink_metadata` that `/run` is a root-owned directory with `mode & 0o022 == 0`, `/run/isg-compute` is a non-symlink directory owned by `uid == 0, gid == 0` with exact mode `0o700` (`mode & 0o7777`), and `/run/isg-compute/worker.sock` is a non-symlink Unix socket owned by `uid == 0, gid == 0` with exact mode `0o600` (`mode & 0o7777`). On the worker side, `isg-compute-worker` checks that `LISTEN_PID` names its own process, `LISTEN_FDS` is `1`, and file descriptor 3 is a connected Unix stream with a root peer according to `SO_PEERCRED`. The following handshake and complete `Start` share one two-second deadline. Each `Hello` is `WorkerHandshake::Hello`, encoded as `{"type":"hello"}` followed by LF.

| Order | Sender | Frame |
| --- | --- | --- |
| 1 | Worker | `Hello` |
| 2 | Broker | `Hello` |
| 3 | Worker | `Hello` |
| 4 | Broker | `Start` with `run_id` and `plan` |

Because `SO_PEERCRED` on the broker's connected socket could name the systemd PID 1 listener, the broker enables `SO_PASSCRED` (`sockopt::PassCred`) and verifies kernel-attached `recvmsg` ancillary `SCM_CREDENTIALS` (`pid > 1`, `uid == isg-compute`, and `gid == isg-compute`, rejecting and closing any unexpected `SCM_RIGHTS` descriptors) on both worker greetings (`SO_PEERCRED` is used instead on the worker's fd 3 peer check in `transport.rs` and on the broker's system D-Bus connection in `systemd_bus.rs`). For systemd unit supervision (`RefUnit`, `UnrefUnit`, `StopUnit`, and exit-state queries), both `stress_physical04.rs` and managed plugin units (`plugins/manager.rs`) connect to `/run/dbus/system_bus_socket` through the shared `systemd_bus` module (`crates/isgd/src/systemd_bus.rs`), which verifies socket `SO_PEERCRED` (`pid == 1`, `uid == 0`), resolves `org.freedesktop.systemd1` via `org.freedesktop.DBus` to its `OwnedUniqueName`, verifies that owner's PID `1` and UID `0`, and pins all `Manager`, `Unit`, `Service`, and `org.freedesktop.DBus.Properties` proxies to that `OwnedUniqueName` with `CacheProperties::No`. `RefUnit` failures are logged via `tracing::warn!` and fail closed. [Systemd bus pinning](../crates/isgd/src/systemd_bus.rs) · [Physical compute scope](../crates/isgd/src/stress_physical04.rs)

The stdio simulator starts directly with `Start`. Both transports use typed UTF-8 JSON Lines, at most 65,536 bytes per frame including LF. Normal event order is `ready`, cumulative `progress` as batches are compared, then one `final`. A setup failure can emit `final` before `ready`. An incomplete write ends the stream. The broker keeps its control channel open and can send one `cancel` for the same nonzero run ID and whole binding. A second `start` or a cancellation for a different job yields `protocol_error` when read as a control message.

The binding carries the PCI domain, bus, device and function (BDF), vendor, daemon-issued generation and optional UUID. Before dispatch, the physical path requires exactly one integrated or discrete GPU with the requested vendor and BDF. The worker reads the BDF from `VK_EXT_pci_bus_info` or resolves a render device reported by `VK_EXT_physical_device_drm` through `/sys/dev/char/<major>:<minor>/device` to its PCI parent. At least one address source must resolve and all resolved addresses must agree. A supplied UUID must match the nonzero Vulkan device UUID in canonical hyphenated form, case-insensitively, with an optional `GPU-` prefix. Missing or ambiguous device identity yields `unsupported`. Each event echoes the original binding, including its generation.

When Vulkan discovery (`vkCreateInstance` or `vkEnumeratePhysicalDevices`) fails with `VK_ERROR_INITIALIZATION_FAILED` — or returns no matching physical GPU — the worker lazily runs `DeviceAccessProbe` (`crates/isg-compute-worker/src/device.rs`, `fence.rs`) on the error path only. `DeviceAccessProbe` performs a zero-AVC `read_dir("/dev")` filename check for `nvidiactl` (never `open()`ing or `stat()`ing `/dev/nvidiactl`) and counts RW-accessible versus `EACCES`/`EPERM` `/dev/dri/renderD*` nodes (ignoring `card*` and non-numeric entries). `classify_vk_discovery` maps `ERROR_INITIALIZATION_FAILED` cleanly to `unsupported` when `/dev/nvidiactl` is absent for NVIDIA, when zero render nodes are RW-accessible for AMD, or during software self-check discovery, while logging a privacy-safe diagnostic summary on `stderr` (pointing operators to `/dev/dri/renderD*` group ownership and `/usr/share/isg/compute-video-group.conf` when render nodes fail with `EACCES`). When required device nodes are accessible, or on post-discovery errors such as `vkCreateDevice`, `ERROR_INITIALIZATION_FAILED` continues to map to `worker_exit`. [Discovery classification](../crates/isg-compute-worker/src/fence.rs) · [Device access probe](../crates/isg-compute-worker/src/device.rs) · [NVIDIA confinement](V04-NVIDIA.md)

## Work, allocation and bandwidth

`expected_min_work` accepts 1 through 1,073,741,824 output words. `timeout_ms` accepts 1 through 3,600,000. The worker validates the plan before allocation. Vulkan batches contain up to 65,536 words, further limited by `maxStorageBufferRange` (`Target::Software` keeps this 65,536-word cap so software self-checks retain their two-batch contract). Four reusable buffers hold the host-visible upload and readback and the device-local source and destination. The worker charges all four Vulkan allocation requirements, including alignment, against an 8 MiB total and a one-eighth limit per heap. If the driver reports a memory budget, the heap allowance also accounts for current usage and leaves a reserve of the smaller of 64 MiB and one eighth of that budget. When an initial batch capacity exceeds the aligned 8 MiB or heap allowance (`insufficient_work`), buffer allocation (`crates/isg-compute-worker/src/buffers.rs`) adaptively halves the batch capacity down to the minimum workgroup/word bound before failing with `insufficient_work`, whereas `unsupported` (for example, no suitable memory type) aborts immediately without shrinking. The simulator uses two buffers of up to 4,096 words each and a 10 ms delay per batch to make cancellation observable.

Each input word derives from the seed and its absolute word index. After the fence signals, the worker invalidates noncoherent readback memory and compares every output with a CPU reference that regenerates the input independently.

| Workload | Shader and independent check | Published rate |
| --- | --- | --- |
| `vram` | The shader complements the input at the same index. The CPU checks `UINT32_MAX - input`. | `vram_gib_s` counts 4 bytes read and 4 written per word, divided by the accumulated device timestamp interval around the dispatches, in GiB/s (2³⁰ bytes/s). |
| `interconnect` | Each output takes the next input, wrapping inside the batch, and adds the destination index XOR `0x85ebca6b` modulo 2³². The CPU follows each source to its destination and subtracts the index-dependent bias. | `interconnect_gb_s` counts 4 bytes uploaded and 4 downloaded per word, divided by the accumulated host round-trip interval, in GB/s (10⁹ bytes/s). |

Device timestamp queries (`crates/isg-compute-worker/src/vulkan.rs`) use `QUERY_FLAGS` (`vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT`) when calling `get_query_pool_results` (keeping `Err(vk::Result::NOT_READY) => Ok(None)` as a defensive fallback) so fence completion does not race host query availability. For `vram`, the worker accumulates raw wrapped counter ticks across batches (`timestamp_ticks` accepts 0 ticks on tiny sub-period tail batches such as 3 words while still rejecting wrap-ambiguous brackets or invalid clock metadata) and converts the summed ticks once at completion via `ticks_to_ns`. Any batch that returns `None` poisons the run's timestamp total, and `ticks_to_ns` still requires positive total ticks and `elapsed_ns >= 1`. The host round trip begins at queue submission and ends after fence completion and readback invalidation, before CPU comparison. It includes the dispatch. `completed_work` counts compared words, including mismatches counted separately in `data_errors`. A bandwidth sample requires a completed run, nonzero compared work, and a usable interval for every batch. Unavailable or ambiguous device timestamps, zero total duration, and the inapplicable rate field yield `null`. [Vulkan runner](../crates/isg-compute-worker/src/vulkan.rs) · [Adaptive buffers](../crates/isg-compute-worker/src/buffers.rs)

## Termination and cleanup

`passed` requires a `completed` termination reason, a positive requested minimum, `completed_work >= expected_min_work` and zero `data_errors`. Read this field in the terminal status to establish a result. A mismatch ends the job with `data_mismatch` after reporting the compared batch. Cancellation and timeout retain counts from previously compared batches. A Vulkan device-loss or out-of-memory error maps to `device_lost` or `out_of_memory`. The allocation policy can yield `insufficient_work`. A broken control pipe gives `worker_exit`, and an expired deadline gives `timed_out`. Diagnosing a GPU hang or driver reset requires separate evidence.

The worker observes cancellation and the job deadline before each submission and polls the fence in slices of at most 10 ms. Normal retirement destroys Vulkan handles, mappings, and memory (`Vulkan::drop`) before `Final` is written (bounded by `plan.timeout_ms`), then shuts down the private stream and joins the watchdog thread cleanly before exiting. If retirement is uncertain, the worker keeps submission resources alive, attempts to flush the terminal event on an intact connection, then calls `_exit` so the kernel can reclaim the process resources. The broker must confirm process exit before releasing the device for another job.

On the broker side (`crates/isgd/src/stress_transport04.rs`, `stress_physical04.rs`), clean post-`Final` reaping uses `CLEAN_EXIT_GRACE` (`2,000 ms`, separate from the shorter cancellation/abort grace and still bounded overall by `plan.timeout_ms`) so normal post-`Final` library teardown above 500 ms does not falsely escalate to `worker_exit`. Once the unit cgroup empties (`populated == false`), the broker checks `ActiveState` and fetches exit evidence in a single `org.freedesktop.DBus.Properties.GetAll("org.freedesktop.systemd1.Service")` call on its `OwnedUniqueName`-pinned `Properties` proxy, requiring `ExecMainCode == CLD_EXITED`, `ExecMainStatus == 0`, and `Result == "success"` (`parse_service_exit_ok`). Transient D-Bus errors (`ExitProbe::TransientBusError`) retry within the active grace window and fail closed to `worker_exit` (`passed: false`) if still unconfirmed at expiry.

A separate watchdog covers blocking driver calls, terminal writes and teardown. After a control frame or broker EOF, the worker has one second to finish. The same grace applies at the plan deadline if the control connection remains open. Expiry terminates only the current worker process. [Broker transport](../crates/isgd/src/stress_transport04.rs) · [Packaging & confinement](V04-PACKAGING.md)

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

Normal builds embed the checked-in `stress.spv`. CI and local verification run `python3 -B scripts/check-shader.py` to enforce two layers of integrity checks without requiring external shader tools for Tier 1: [Shader check script](../scripts/check-shader.py) · [Shader source](../crates/isg-compute-worker/shaders/stress.comp) · [Embedded SPIR-V](../crates/isg-compute-worker/shaders/stress.spv)

- **Tier 1 (always)**: verifies the exact pinned SHA-256 digests of `stress.comp` and `stress.spv`, valid SPIR-V magic (`0x07230203`), 4-byte word alignment, and zero debug/path-leak opcodes (`OpSource`, `OpSourceContinued`, `OpSourceExtension`, `OpName`, `OpMemberName`, `OpString`, `OpLine`, `OpNoLine`, `OpModuleProcessed`).
- **Tier 2 (when `spirv-val` / `glslangValidator` are installed or `--require-compiler` is passed)**: validates `stress.spv` with `spirv-val --target-env vulkan1.1`, recompiles `stress.comp` to a temporary file with `-V --target-env vulkan1.1 -g0 -S comp`, validates the recompiled SPIR-V, and asserts byte-exact equality when `glslangValidator` matches the checked-in `15.1.0` compiler baseline.

To reproduce `stress.spv` manually, copy the original `stress.comp` to a working directory and run these commands there with glslangValidator 15.1.0 and SPIRV-Tools 2025.1.

```sh
python3 -B scripts/check-shader.py
glslangValidator -V --target-env vulkan1.1 -g0 -S comp -o stress.spv stress.comp
spirv-val --target-env vulkan1.1 stress.spv
sha256sum stress.comp stress.spv
wc -c < stress.spv
```

| File | SHA-256 |
| --- | --- |
| `stress.comp` | `5bd743cb630d54d5e06cb3564c567928e28fb92f002d7d4da3a11817274f1bd0` |
| `stress.spv` (1,776 bytes) | `a143ea2e63ad581ea573231e4631ea00693719d2f2366bdf0b5e234f604d4069` |
