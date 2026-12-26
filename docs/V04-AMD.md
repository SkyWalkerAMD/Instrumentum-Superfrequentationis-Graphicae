# AMD telemetry, tuning readback and simulated controls

`isgctl telemetry gpu` retrieves GPU observations from the connected daemon. Use `--device` with a full PCI address to select one. Clients can discover current bindings through the lightweight `gpu.inventory` method, then request `gpu.observations` separately for each BDF on larger systems. The top-level `simulated` field identifies the daemon mode. `--sim` requires a simulator and the daemon enforces that requirement.

```sh
isgctl --json telemetry inventory
isgctl --json telemetry gpu
isgctl --sim --json telemetry gpu --device 0000:7e:00.0
isgctl --sim --json amd-tuning read --device 0000:7e:00.0
```

## Reading hardware telemetry

On Linux, `amdgpu-sysfs` reads display or processing-accelerator functions with PCI vendor `0x1002` and a driver link resolving to `amdgpu`. It pins the PCI directory, verifies the full domain:bus:device.function before and after sampling, and selects a single `amdgpu` hwmon beneath that function. When present, the hwmon `device` link must resolve to the same PCI device. Ambiguous hwmon data leaves the PCI function's own counters independently readable. The public binding includes `bdf`, `vendor`, `generation` and `uuid`. The physical AMD provider reports `uuid: null`. Rediscover the binding after device replacement, driver rebinding or a daemon restart.

| Linux source | Reported metric and unit |
| --- | --- |
| `gpu_busy_percent`, `mem_busy_percent` | `gpu_utilization`, `memory_utilization` in `%` |
| `mem_info_vram_used`, `mem_info_vram_total` | `vram_used`, `vram_total` in bytes |
| `current_link_speed`, `current_link_width` | `pcie_current_link_speed` in GT/s per lane and `pcie_current_link_width` in lanes, as negotiated by the PCIe link. |
| `max_link_speed`, `max_link_width` | `pcie_max_link_speed` in GT/s per lane and `pcie_max_link_width` in lanes, as advertised by the device. |
| `freq1_input`, `freq2_input` | `graphics_clock`, `memory_clock` in MHz, dividing Hz by 1,000,000 |
| `power1_input`, `power1_average`, `power1_cap` | `power_instant`, `power_average`, `power_limit` in W, dividing microwatts by 1,000,000 |
| `power1_cap_min`, `power1_cap_max`, `power1_cap_default` | `power_limit_min`, `power_limit_max` and `power_limit_default` in W give the driver's reported cap range and default. |
| `tempN_input` with a unique `tempN_label` | `edge` gives `gpu_temperature`, `junction` gives `hotspot_temperature`, and `mem` gives `memory_temperature`. Divide millidegrees by 1,000 for °C (wire unit `C`). |
| `fan1_input`, `pwm1` | `fan_speed` in `RPM` from the tachometer. `fan_pwm_setting` in raw `PWM` counts from 0 to 255. |
| `fan1_target`, `pwm1_enable` | `fan_target` in `RPM` is the requested speed. `fan_pwm_mode` is the driver's numeric control-mode code. |
| `in0_input` | `voltage_input` in mV |

PCIe link speed describes signaling per lane. Application throughput is measured separately by the interconnect workload. A link-speed attribute containing an unknown value or an unrecognized unit yields a null reading for that source.

A missing, unrecognized or duplicate temperature label can still yield a generic `temperature` reading identified by its input channel. On an APU, the driver's power domain can include both CPU and graphics. Attribute the value to that reported domain. For `gpu_metrics`, a valid length-checked header supplies `gpu_metrics_format_revision` and `gpu_metrics_content_revision`. The versioned `gpu_metrics_payload` stays `unsupported` with a null value. A malformed header yields `unavailable`.

Each reading identifies the provider, full device address, source channel, metric and unit in `key`. Successful direct reads include `sample_seq`, `collected_at_mono_ns`, `bus_epoch` and a `provider_epoch` matching the binding generation as a string. The monotonic timestamp records collection by the daemon. Both AMD providers report `time_basis: "direct_read"` and `ttl_ns: 1000000000` (one second). A failed source carries its own `unsupported`, `permission_denied`, `timeout` or `unavailable` status. Its value, sequence and collection time are null. An `ok` value of zero is a valid observation.

## Read current hardware tuning

Use `isgctl --json amd-tuning read --device "$BDF"` (or send `amd.tuning.read` with the AMD binding from `gpu.inventory` and `require_sim: false` on a hardware daemon). A complete reply has `simulated: false`. The daemon checks the PCI and driver incarnation before and after reading and compares two consecutive complete snapshots. A change during readback requires a fresh query.

| Device attribute | Values recognized in v0.4 |
| --- | --- |
| `pp_od_clk_voltage` | In `OD_SCLK`, indexed MHz rows 0 and 1 supply the absolute core minimum and maximum. `OD_VDDGFX_OFFSET` supplies one signed mV offset. The corresponding `OD_RANGE` entries supply inclusive MHz and mV ranges when the driver labels both bounds. |
| `gpu_od/fan_ctrl/fan_curve` | The complete tuning model uses exactly five indexed `OD_FAN_CURVE` rows in driver order, each with a temperature in °C and duty in percent. The two labeled `OD_RANGE` rows can supply the temperature and duty ranges. |

A missing range stays null. A bounds-only range has null `step` and `step_origin`. Duplicate sections, inconsistent bounds and legacy voltage/frequency state tables cannot establish a complete tuning model. `gpu.observations` still publishes independently identifiable settings and range endpoints. For a valid curve of a different length, `fan_curve_point_count` and the individual `driver_fan_point_temperature` and `driver_fan_point_duty` readings describe that driver's actual table. The reader accepts at most 4,096 bytes per attribute and 32 points per observed fan curve. Physical files are opened read-only. [OverDrive readback](../crates/isg-amdgpu/src/overdrive.rs) · [Physical GPU acceptance plan](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)

## Simulated controls

The `sim-amdgpu` device at `0000:7e:00.0` exposes synthetic idle readings and in-memory settings. Its configured clocks, signed voltage offset and fan anchors have separate channels from the graphics clock and tachometer sensors. Those two sensors report `unsupported` in the simulator. Physical AMD devices expose read-only telemetry through `gpu.observations` and read-only tuning state via `amd.tuning.read` (returning `simulated: false` when the driver exposes complete OverDrive core clock, voltage-offset and five-point fan-curve attributes, or `unsupported` when those attributes are absent or incomplete, such as a legacy P-state table or a non-five-point fan curve). Physical `amd.tuning.write` is unconditionally `unsupported`.

Use either the native `isgctl amd-tuning` subcommands (`isg-gui` also exposes an **AMD tuning** view) or the local daemon's framed JSON-RPC methods for tuning. `amd.tuning.read` returns the binding, mode, capabilities and current settings. `amd.tuning.write` accepts a complete `tuning` object and returns the validated state. The daemon checks the Unix socket peer's credentials for writes (root or `isg-admin`, including supplementary membership) and matches all four binding fields. `isgctl whoami` shows the connection's effective permission. Sleep preparation and read-only maintenance also block writes.

```sh
# Read current simulated AMD state and apply a signed voltage offset via CLI
isgctl --sim --json amd-tuning read --device 0000:7e:00.0 > amd-state.json
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --tuning @amd-state.json --voltage-offset-mv -25

# Or supply all scalar fields and all 5 fan anchors explicitly
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --core-min-mhz 600 --core-max-mhz 2500 --voltage-offset-mv -25 \
    --fan-point 35=10 --fan-point 50=30 --fan-point 65=55 --fan-point 80=80 --fan-point 95=100

# Explicit clamping on the simulator
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --tuning @amd-state.json --voltage-offset-mv -153 --core-max-mhz 2413 --clamp
```

Set `core_min_mhz` at or below `core_max_mhz` and supply `voltage_offset_mv` as a signed integer. `fan_curve` takes exactly five `{temperature_c, duty_percent}` anchors in the supplied order. Temperatures must strictly increase and duties must be nondecreasing. With `clamp` omitted or `false`, every value must satisfy the device's inclusive bounds and declared step. Fan duty must be between 0 and 100 percent. An invalid request leaves the complete current state intact.

To request clamping, add `"clamp": true` alongside `binding`, `require_sim` and `tuning` in the simulated write. Each scalar uses its own reported range. A declared step and origin select the nearest legal value within that range, with an exact tie going to the numerically lower setting. For example, a request halfway between −95 mV and −85 mV selects −95 mV. A range with no declared step uses its bounds. On the built-in simulator a requested −153 mV offset becomes −150 mV, and a requested 2,413 MHz maximum becomes 2,425 MHz.

The daemon checks the order both before and after clamping. Crossed clock limits, two temperatures that collapse to the same value, missing ranges or an unusable step declaration reject the entire write. Fan anchors retain their submitted indices. The returned `tuning` contains the full effective settings actually applied to the simulator. Physical tuning remains read-only.

This Linux Python 3 example uses the current binding and all five existing anchors to set a simulated offset of −25 mV. It uses the same `ISG_SOCKET` override as the CLI and preserves the full integer generation.

```python
import itertools
import json
import os
import socket
import struct

bdf = "0000:7e:00.0"
with socket.socket(socket.AF_UNIX) as sock:
    sock.settimeout(5)
    sock.connect(os.environ.get("ISG_SOCKET", "/run/isg/isgd.sock"))
    with sock.makefile("rb") as replies:
        ids = itertools.count(1)

        def rpc(method, params):
            rid = next(ids)
            request = dict(jsonrpc="2.0", id=rid, method=method, params=params)
            body = json.dumps(request).encode("utf-8")
            sock.sendall(struct.pack("!I", len(body)) + body)
            size, = struct.unpack("!I", replies.read(4))
            if not 1 <= size <= 65536:
                raise ValueError("invalid reply size")
            reply = json.loads(replies.read(size))
            if reply.get("jsonrpc") != "2.0" or reply.get("id") != rid:
                raise ValueError("unexpected RPC reply")
            if "error" in reply:
                raise RuntimeError(reply["error"])
            return reply["result"]

        obs = rpc("gpu.observations", {"device": bdf, "require_sim": True})
        gpu, = obs["devices"]
        binding = gpu["binding"]
        if not obs["simulated"] or binding["vendor"] != "amd" or binding["bdf"] != bdf:
            raise ValueError("unexpected GPU")
        target = {"binding": binding, "require_sim": True}
        state = rpc("amd.tuning.read", target)
        if not state["simulated"] or state["binding"] != binding:
            raise ValueError("unexpected tuning state")
        candidate = dict(state["tuning"], voltage_offset_mv=-25)
        applied = rpc("amd.tuning.write", {**target, "tuning": candidate})
        if (not applied["simulated"] or applied["binding"] != binding
                or applied["tuning"] != candidate):
            raise ValueError("unexpected tuning readback")
        print(applied["tuning"])
```

### Simulated AMD fault and scenario injection

On `isgd --sim`, administrators can deterministically inject faults against `0000:7e:00.0` via `isgctl sim-inject --device 0000:7e:00.0 --fault <JSON>`. Fault injection is strictly simulator-only (`-32004` on hardware daemons, `-32003` for non-admin sessions) and leaves the physical `amdgpu-sysfs` observer completely untouched and read-only. AMD fault injection also works when the NVML `isg-sim` process is offline.

| `amd_scenario` value | Deterministic `sim-amdgpu` effect |
| --- | --- |
| `overdrive_clamp` | Tightens simulated capabilities (`core_min_mhz` 300–2000 step 50, `core_max_mhz` 500–2200 step 50, `voltage_offset_mv` −100–0 step 10) and snaps stored tuning into range for testing strict `-32602` rejection versus `--clamp`. |
| `read_unsupported` | Causes `amd.tuning.read` to fail with `-32004` and marks OverDrive `configured_*` observation channels `unsupported` (`value: null`) while keeping `gpu_utilization` and `gpu_temperature` readable. |
| `write_unsupported` | Restores `amd.tuning.read` while making `amd.tuning.write` fail atomically with `-32004`. |
| `device_loss` | Marks `0000:7e:00.0` offline: omitted from `gpu.inventory`, scoped `gpu.inventory`/`gpu.observations`/`amd.tuning.*` return `-32005`, and any active simulated AMD stress run transitions to `device_lost`. |
| `generation_change` | Brings `0000:7e:00.0` online with a strictly newer broker generation, causing stale bindings to fail with `-32010` while preserving tuning for fresh bindings. |
| `reset` | Restores default capabilities, tuning, UUID (`SIM-AMD-7E00`), temperature, and fault-free online state (advancing generation if previously offline). |

Fine-grained `SimFault` payloads are also supported for `0000:7e:00.0`: `amd_tuning_fault` (`read`/`write` `ErrorKind`), `amd_tuning_caps` (custom `AmdTuningCaps`), `lose_device`, `reconnect`, `replace_device` (`uuid`), `temperature` (`c` in −100..=250), `stale` (`gpu_temperature`, `temperature`, `gpu_utilization`, or `all`), and `clear_faults`.

```sh
isgctl --json sim-inject --device 0000:7e:00.0 --fault '{"kind":"amd_scenario","scenario":"overdrive_clamp"}'
isgctl --json sim-inject --device 0000:7e:00.0 --fault '{"kind":"amd_scenario","scenario":"device_loss"}'
isgctl --json sim-inject --device 0000:7e:00.0 --fault '{"kind":"amd_scenario","scenario":"reset"}'
```

[Daemon operations](V04-DAEMON.md) · [v0.4 GPU protocol](V04-GPU-COMPUTE-SPEC.md) · [AMD sysfs observer](../crates/isg-amdgpu/src/sysfs.rs) · [Hardware acceptance](HARDWARE-ACCEPTANCE.md)
