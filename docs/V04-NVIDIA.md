# NVIDIA observations and V/F tables in v0.4

`isgctl --json telemetry gpu` lists GPUs visible to the daemon. Add `--device BDF` to select one. On a simulator connection, `isgctl --sim --json telemetry gpu --device 0000:21:00.0` reads the first modeled NVIDIA card. The equivalent read-only request on the public daemon socket is

```json
{"jsonrpc":"2.0","id":1,"method":"gpu.observations","params":{"device":"0000:21:00.0","require_sim":true}}
```

The result reports `simulated` and a `devices` array. Each NVIDIA entry has a `binding`, a `provider` (`nvml` on hardware or `sim.nvml` in simulation), and individual `readings`. On hardware, each metric depends on the selected card and driver. Examples include graphics and memory clocks in MHz, temperature in °C, power in mW and utilization in percent. Read the unit in `key.unit` and check `status`, `collected_at_mono_ns`, `time_basis` and `ttl_ns` for each value. A card can report an `ok` clock and an `unsupported` sensor in the same reply. A reported zero is a value. A missing measurement is `null`. [NVML readings](../crates/isg-nvml-hal/src/sensors.rs)

## Selecting the GPU for V/F requests

Copy the selected entry's entire `binding` into the request. It includes `vendor`, PCI `bdf`, `uuid` and the daemon-issued `generation`. Preserve the generation as an exact integer. The daemon maps that public token to the backend's native device identity and checks both before access. A stale binding fails even if a replacement occupies the same PCI address. After a daemon restart or device replacement, query observations again and confirm the target before retrying. `require_sim: true` also makes the receiving daemon verify simulation mode. [Binding checks](../crates/isgd/src/gpu04.rs)

| Public RPC | Parameters for the selected simulated NVIDIA GPU |
| --- | --- |
| `vf.read` | Send `binding`, `"domain":"graphics"`, `"table":"base"` or `"table":"current"`, and `"require_sim":true`. The read defaults are `graphics` and `current`. |
| `vf.write` | Send `binding`, `"domain":"graphics"`, `"require_sim":true` and a `points` array. For example, `[{"index":0,"offset_mhz":15},{"index":255,"offset_mhz":-10}]` sets two absolute offsets in MHz. |

The simulator's **Base** table contains the modeled voltage and base clock at each node, with zero offsets and no lock. **Current** contains the applied offsets and lock. Each row gives voltage in millivolts (`mv`) and effective frequency in MHz as `base_mhz + offset_mhz`. Other clock domains return `unsupported`. [Request and result types](../crates/isg-protocol/src/v04/tuning.rs) · [Simulator tables](../crates/isg-sim/src/scan_device.rs)

A sparse write accepts 1 through 256 adjustments with unique indexes from 0 through 255 on the modeled 256-node table. The selected card's offset limits are inclusive. Each resulting clock must be positive and fit the signed MHz range. Empty or 257-entry requests, repeated indexes, indexes outside the table and out-of-range offsets fail validation. Unspecified rows, coordinates and the lock are preserved. [Validation and boundary tests](../crates/isg-nvml-hal/src/vf_validation.rs)

## Writes and freshness

`vf.read` requires read access. `vf.write` requires a local socket peer authenticated as root or a member of `isg-admin` and a writable GPU free of scanner or trial reservations. The simulator validates the change against a fresh Current table, applies it, then reads Current again from the same GPU and clock domain. Success returns that uncached readback after comparing every row and the lock. A mismatch returns a readback error. [Daemon adapter](../crates/isgd/src/gpu_nv04.rs)

Every successful `vf.read` or `vf.write` returns `binding`, `simulated`, `domain`, `table`, `curve` and its provenance. `sampled_at_ns` is the acquisition time on the simulator's monotonic clock. `cache_age_ms` is the sample age in whole milliseconds, `cached` identifies a reused sample, and `source` is `sim.nvidia.graphics.base` or `sim.nvidia.graphics.current`. A fresh sample has `cached: false` and age zero. An immediate cache hit can also have age zero.

`isgd` defaults to `--vf-cache-ms 2000` for Current. At expiry the simulator fetches again. `--vf-cache-ms 0` bypasses caching. Base always reads fresh. A graphics P0 or legacy global scalar offset, a clock lock, or a scanner mutation invalidates Current for that card across clients. [Cache rules](../crates/isg-nvml-hal/src/vf_cache.rs) · [Simulator read and write paths](../crates/isg-sim/src/lib.rs)

## Physical NVIDIA capability

The NVML backend reports exact point reads and writes as `unsupported`. It lacks an exact per-node setter with same-domain readback. Inspect `isgctl --json probe-caps --device BDF` for the card's scalar controls. The v0.3 `vf preview` workflow continues to fit a draft to the available scalar offset and optional clock cap, with predicted frequencies and error estimates. Real-hardware acceptance remains pending. [NVML capabilities](../crates/isg-nvml-hal/src/real.rs) · [Scalar preview](USER-GUIDE.md) · [Hardware acceptance](HARDWARE-ACCEPTANCE.md)

| Capability group | Physical backend coverage |
| --- | --- |
| Inventory and display | NVML enumerates the physical GPU, driver, UUID and PCI address. Display connector timing, VRR, compositor state and display-driver restart have no operation in this adapter. |
| Temperatures | The core temperature and the slowdown and shutdown thresholds have individual readings. The dedicated memory-temperature field can succeed independently. The maximum-die stream reports `unavailable` because its sensor identity is unverified. Hotspot, memory junction, inlet and NPU temperatures require identified sources. |
| Memory, clocks and utilization | Per-card readings include graphics and memory clocks, P-state, supported memory accounting, GPU and memory utilization, and available video-engine activity. Driver integration windows and the application's sample TTL have separate meanings. |
| PCIe throughput | On channel `pcie`, `transmit_native` and `receive_native` retain the source's unit and reading status. NVML reports `KB/s` without a verified byte multiplier. Its `transmit_gb_s` and `receive_gb_s` values are therefore null and carry `unavailable` when the raw read succeeds. A source reporting `B/s` divides by 1,000,000,000 for decimal `GB/s`. The simulator accepts device-scoped captures of `pcie.transmit` and `pcie.receive` in `B/s`, including zero. |
| Performance limits and errors | Per-reason flags use the device's supported and active masks. Idle, software power, hardware slowdown, thermal events and power braking have separate source status. The backend exposes no verified cumulative count or duration for these flags. ECC reports current and pending enablement and separate corrected/uncorrected volatile/aggregate counters. A driver error or count above 2⁵³ produces a missing value in the floating-point reading. Compare samples within their provider generation and counter lifetime. The watchdog owns Xid event dequeues. |
| Cooling and power | Per-device probes cover individual fans, manual targets, default-policy restore, board power limits and limits actually enforced. The driver's RPM reading describes its reported fan speed. Mechanical tachometer readings, rail power and connector currents require their own sources. Firmware fan-table programming, protected rail controls and overcurrent policies have no setter here. |
| Clock and thermal tuning | Use the reported P-state and domain bounds for scalar offsets. A clock cap requires its own advertised support and readback semantics. Generic target-temperature writes, extended P-state controls, voltage rails, cross-domain ratios and exact physical point-table writes are unavailable. |
| Firmware and silicon characterization | The adapter has no calibrated chip-quality or binning reading, firmware V/F model export, board reset or system-wide driver restart. Device changes establish a new binding for subsequent commands. |

Native and decimal throughput readings share their successful acquisition timestamp when conversion is known. Legacy telemetry keeps its original PCIe metrics and `KB/s` unit. [PCIe unit conversion](../crates/isg-nvml-hal/src/gpu_observation.rs) · [Typed NVML queries](../crates/isg-nvml-hal/src/abi.rs)
