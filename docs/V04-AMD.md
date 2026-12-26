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
| `mem_info_vis_vram_{used,total}`, `mem_info_gtt_{used,total}` | Visible VRAM and GTT usage/totals in bytes |
| `current_link_speed`, `current_link_width` | `pcie_current_link_speed` in GT/s per lane and `pcie_current_link_width` in lanes, as negotiated by the PCIe link. |
| `max_link_speed`, `max_link_width`, `pcie_replay_count` | `pcie_max_link_speed` in GT/s per lane, `pcie_max_link_width` in lanes, and `pcie_replay_count` (`count`). |
| `freq1_input`, `freq2_input` | `graphics_clock`, `memory_clock` in MHz, dividing Hz by 1,000,000 |
| `pp_dpm_{sclk,mclk,socclk,fclk}`, `power_dpm_force_performance_level` | Active `*`-marked DPM clock (`MHz`) and level (`index`), plus current DPM performance level mode. |
| `power1_input`, `power1_average`, `power1_cap` | `power_instant`, `power_average`, `power_limit` in W, dividing microwatts by 1,000,000 |
| `power1_cap_min`, `power1_cap_max`, `power1_cap_default` | `power_limit_min`, `power_limit_max` and `power_limit_default` in W give the driver's reported cap range and default. |
| `tempN_input` and `tempN_{crit,crit_hyst,emergency}` with a unique `tempN_label` | `edge` gives `gpu_temperature`, `junction` gives `hotspot_temperature`, and `mem` gives `memory_temperature` (plus corresponding critical/hysteresis/emergency limits). Divide millidegrees by 1,000 for °C (wire unit `C`). |
| `fan1_input`, `fan1_{min,max,enable}`, `pwm1`, `pwm1_{min,max}` | `fan_speed` in `RPM` from the tachometer, fan RPM limits/enable state, and `fan_pwm_setting` / PWM limits in raw `PWM` counts from 0 to 255. |
| `fan1_target`, `pwm1_enable` | `fan_target` in `RPM` is the requested speed. `fan_pwm_mode` is the driver's numeric control-mode code. |
| `in0_input` (with `in0_label` / `in1_label`) | `voltage_input` in mV when labeled `vddgfx` (or legacy fallback when `in0_label` is absent); `vddnb_voltage` when labeled `vddnb` (never mislabels `vddnb` or unknown rails as core `voltage_input`). |
| `ras/{umc,gfx,sdma}_err_count`, `ras/gpu_vram_bad_pages` | Read-only RAS error counts (`ce`/`ue` and optional `de`) and retired VRAM bad-page counts. |

PCIe link speed describes signaling per lane. Application throughput is measured separately by the interconnect workload. A link-speed attribute containing an unknown value or an unrecognized unit yields a null reading for that source. Non-compositor DRM display connector attributes (`connector_count`, `connector_connected`, `connector_enabled`, `connector_dpms`, `connector_modes_count`, `connector_edid_present`, with monotonic `sample_seq`) are appended separately by `drm-sysfs` (and mirrored deterministically in `--sim`).

A missing, unrecognized or duplicate temperature label can still yield a generic `temperature` reading identified by its input channel. On an APU, the driver's power domain can include both CPU and graphics. Attribute the value to that reported domain. For `gpu_metrics`, a valid length-checked header supplies `gpu_metrics_format_revision` and `gpu_metrics_content_revision`, and exact upstream Linux kernel `kgd_pp_interface.h` layouts (`v1.3` 120B, `v1.4` 288B, `v1.5` 352B, `v2.1` 120B, `v2.2` 128B, `v2.3` 152B, `v2.4` 168B, and `v3.0` 264B) are decoded read-only with strict `(format_revision, content_revision, structure_size)` validation, mapping `0xFFFF`/`0xFFFF_FFFF`/`0xFFFF_FFFF_FFFF_FFFF` sentinels to `unavailable`. Unknown or mismatched revisions remain `unsupported` with a null value, and a malformed header yields `unavailable`.

Each reading identifies the provider, full device address, source channel, metric and unit in `key`. Successful direct reads include `sample_seq`, `collected_at_mono_ns`, `bus_epoch` and a `provider_epoch` matching the binding generation as a string. The monotonic timestamp records collection by the daemon. Both AMD providers report `time_basis: "direct_read"` and `ttl_ns: 1000000000` (one second). A failed source carries its own `unsupported`, `permission_denied`, `timeout` or `unavailable` status. Its value, sequence and collection time are null. An `ok` value of zero is a valid observation.

## Read current hardware tuning

Use `isgctl --json amd-tuning read --device "$BDF"` (or send `amd.tuning.read` with the AMD binding from `gpu.inventory` and `require_sim: false` on a hardware daemon). A complete reply has `simulated: false`. The daemon checks the PCI and driver incarnation before and after reading and compares two consecutive complete snapshots. A change during readback requires a fresh query.

| Device attribute | Values recognized (read-only) |
| --- | --- |
| `pp_od_clk_voltage` | In `OD_SCLK`, indexed MHz rows 0 and 1 supply the absolute core minimum and maximum. `OD_VDDGFX_OFFSET` supplies one signed mV offset. `OD_MCLK` (with `OD_RANGE: MCLK`) and RDNA4 `OD_SCLK_OFFSET` (with `OD_RANGE: SCLK_OFFSET`) are also parsed as read-only observations. The corresponding `OD_RANGE` entries supply inclusive MHz and mV ranges when the driver labels both bounds. |
| `gpu_od/fan_ctrl/fan_curve` | The complete tuning model uses exactly five indexed `OD_FAN_CURVE` rows in driver order, each with a temperature in °C and duty in percent (including stock unprogrammed all-zero RDNA3 curves). Both `FAN_CURVE(hotspot temp)` and `FAN_CURVE(temp)` `OD_RANGE` labels are recognized (duplicate or conflicting keys yield `unavailable`). |
| `gpu_od/fan_ctrl/*` siblings | Read-only observations for `fan_zero_rpm_enable`, `fan_zero_rpm_stop_temperature`, `fan_minimum_pwm`, `fan_target_temperature`, `acoustic_limit_rpm_threshold`, and `acoustic_target_rpm_threshold` (with `OD_RANGE` bounds) and per-file `unsupported`/`unavailable`/`permission_denied` isolation. |

A missing range stays null. A bounds-only range has null `step` and `step_origin`. Duplicate sections, inconsistent bounds and legacy voltage/frequency state tables cannot establish a complete tuning model. `gpu.observations` still publishes independently identifiable settings and range endpoints. For a valid curve of a different length, `fan_curve_point_count` and the individual `driver_fan_point_temperature` and `driver_fan_point_duty` readings describe that driver's actual table. The reader accepts at most 4,096 bytes per attribute and 32 points per observed fan curve. Physical files are opened read-only. [OverDrive readback](../crates/isg-amdgpu/src/overdrive.rs) · [Physical GPU acceptance plan](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)

## Simulated controls

The `sim-amdgpu` device at `0000:7e:00.0` exposes 43 synthetic observation readings (mirroring physical `amdgpu-sysfs` and OverDrive range channels including `hotspot_temperature`, `memory_temperature`, `memory_utilization`, `vram_{used,total}`, `power_{instant,average,limit,limit_min,limit_max,limit_default}`, `pcie_{current,max}_link_{speed,width}`, `fan_pwm_setting`, `voltage_input`, capability range endpoints, and `fan_curve_point_count`) on the unified session monotonic clock domain alongside simulated `drm-sysfs` connector readings, plus in-memory settings. Its configured clocks, signed voltage offset and fan anchors have separate channels from the graphics clock and tachometer sensors; those two sensors (`graphics_clock` and `fan_speed`) permanently report `unsupported` in the simulator. Physical AMD devices expose read-only telemetry through `gpu.observations` and read-only tuning state via `amd.tuning.read` (returning `simulated: false` when the driver exposes complete OverDrive core clock, voltage-offset and five-point fan-curve attributes, or `unsupported` when those attributes are absent or incomplete, such as a legacy P-state table or a non-five-point fan curve). Physical `amd.tuning.write` is unconditionally `unsupported`.

Use either the native `isgctl amd-tuning` subcommands (`isg-gui` also exposes an **AMD tuning** view with **Copy JSON** and unsaved-draft indicator) or the local daemon's framed JSON-RPC methods for tuning. `amd.tuning.read` returns the binding, mode, capabilities and current settings. `amd.tuning.write` accepts a complete `tuning` object and returns the validated state (and immediately captures a v2 recording observation snapshot when v2 recording is active). The daemon checks the Unix socket peer's credentials for writes (root or `isg-admin`, including supplementary membership) and matches all four binding fields. `isgctl whoami` shows the connection's effective permission. Sleep preparation and read-only maintenance also block writes, and clearing maintenance mode works for verified (and offline/lost) AMD devices so an AMD GPU can never be permanently stranded in read-only maintenance.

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

On `isgd --sim`, administrators can deterministically inject faults against `0000:7e:00.0` via typed `isgctl sim-inject --device 0000:7e:00.0` flags (`--amd-scenario`, `--amd-read-fault`, `--amd-write-fault`, `--amd-tuning-caps`, `--clear-faults`), legacy raw JSON (`--fault <JSON>`), or the desktop **Simulator → AMD simulator (0000:7e:00.0)** panel. Fault injection is strictly simulator-only (`-32004` on hardware daemons, `-32003` for non-admin sessions) and leaves the physical `amdgpu-sysfs` observer completely untouched and read-only. AMD fault injection also works when the NVML `isg-sim` process is offline (and in `isg-gui` even when no NVML GPU is selected).

| `amd_scenario` value | Deterministic `sim-amdgpu` effect |
| --- | --- |
| `overdrive_clamp` | Tightens simulated capabilities (`core_min_mhz` 300–2000 step 50, `core_max_mhz` 500–2200 step 50, `voltage_offset_mv` −100–0 step 10) and snaps stored tuning into range for testing strict `-32602` rejection versus `--clamp`. |
| `read_unsupported` | Causes `amd.tuning.read` to fail with `-32004` and marks OverDrive `configured_*` observation channels `unsupported` (`value: null`) while keeping `gpu_utilization` and `gpu_temperature` readable. |
| `write_unsupported` | Restores `amd.tuning.read` while making `amd.tuning.write` fail atomically with `-32004`. |
| `device_loss` | Marks `0000:7e:00.0` offline: omitted from `gpu.inventory`, scoped `gpu.inventory`/`gpu.observations`/`amd.tuning.*` return `-32005`, and any active simulated AMD stress run transitions to `device_lost`. |
| `generation_change` | Brings `0000:7e:00.0` online with a strictly newer broker generation, causing stale bindings to fail with `-32010` while preserving tuning for fresh bindings. |
| `reset` | Restores default capabilities, tuning, UUID (`SIM-AMD-7E00`), temperature, and fault-free online state (advancing generation if previously offline). |

Fine-grained `SimFault` payloads are also supported for `0000:7e:00.0`: `amd_tuning_fault` (`read`/`write` `ErrorKind`), `amd_tuning_caps` (custom `AmdTuningCaps`), `lose_device`, `reconnect`, `replace_device` (`uuid`), `temperature` (`c` in −100..=250), `stale` (any of the 33 live emitted metric names plus `temperature` or `all`), and `clear_faults`.

```sh
# Typed CLI flags (also enumerated in Bash/Zsh/Fish completions)
isgctl --json sim-inject --device 0000:7e:00.0 --amd-scenario overdrive_clamp
isgctl --json sim-inject --device 0000:7e:00.0 --amd-read-fault unsupported --amd-write-fault permission
isgctl --json sim-inject --device 0000:7e:00.0 --clear-faults
isgctl --json sim-inject --device 0000:7e:00.0 --amd-scenario reset

# Equivalent raw JSON payload remains supported
isgctl --json sim-inject --device 0000:7e:00.0 --fault '{"kind":"amd_scenario","scenario":"device_loss"}'
```

[Daemon operations](V04-DAEMON.md) · [v0.4 GPU protocol](V04-GPU-COMPUTE-SPEC.md) · [AMD sysfs observer](../crates/isg-amdgpu/src/sysfs.rs) · [Hardware acceptance](HARDWARE-ACCEPTANCE.md)
