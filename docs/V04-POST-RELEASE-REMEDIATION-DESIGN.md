# ISG v0.4.0 Post-Release Remediation Design

> **Document Date**: `2026-12-25` (JST / `Asia/Tokyo`)  
> **Immutable Baseline**: `v0.4.0` (`d1ff6b9b783dd977ac7f215d55495eef3990ee88`, annotated tag `55a747e6a961d1bfd4441472f9a0f5f34afeae02`, `isg-0.4.0-src.tar.gz` SHA-256 `9363859c30909e95fe008d23adba0683d684754d7462b278a26febab03fbe5cb`)  
> **Stock `v0.4.0` Baseline Gate (STRICT DESIGN-ONLY BOUNDARY)**: **Zero Rust source, systemd unit, SELinux policy, packaging script, or CI workflow changes are applied on this branch.** All runtime, policy, and packaging remediations specified below are strictly gated on first completing final `v0.4.0` (`d1ff6b9`) four-machine re-verification and **stock `v0.4.0` physical NVIDIA/AMD GPU baseline receipt capture** on unmodified `v0.4.0`. Unconditional fixes and baseline-evidence-gated items are separated explicitly below, and every implemented guard requires `break -> fail -> restore -> pass` mutation verification before merge.

**Related Documentation**: [Four-Machine Re-Verification](V04-FOUR-MACHINE-REVERIFICATION.md) · [Physical GPU Acceptance Plan](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) · [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md) · [v0.4 Packaging](V04-PACKAGING.md) · [Compute Worker](V04-COMPUTE-WORKER.md) · [NVIDIA Support](V04-NVIDIA.md) · [AMD Support](V04-AMD.md) · [Hardware Acceptance](HARDWARE-ACCEPTANCE.md) · [v0.4 GPU Compute Spec](V04-GPU-COMPUTE-SPEC.md) · [v0.4 Daemon](V04-DAEMON.md)

*Authoritative `v0.4.0` invariants*: All remediations in this document preserve the release invariants codified across [v0.4 GPU Compute Spec](V04-GPU-COMPUTE-SPEC.md), [Compute Worker](V04-COMPUTE-WORKER.md), [v0.4 Packaging](V04-PACKAGING.md), and [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md) — exact `(bdf, vendor, generation, uuid)` binding with zero GPU 0 fallback; `vram_gib_s` (binary GiB/s, $2^{30}$ B/s, `device_timestamp`) vs `interconnect_gb_s` (decimal GB/s, $10^9$ B/s, `host_round_trip`) with `bytes == 8 * completed_work`; strict `passed` verdict (`expected_min_work >= 1`, `termination_reason == Completed`, `completed_work >= expected_min_work`, `data_errors == 0`); absent sensors kept `null` (never synthesized as `0`); public client socket disconnect never cancels an active stress run; zero Enforcing AVCs; and installation never modifies host GPU device ownership or permissions.

---

## Table of Contents

- [Executive Summary & Staged Implementation Order](#executive-summary--staged-implementation-order)
  - [Post-Release Findings Inventory](#post-release-findings-inventory)
  - [Staged Implementation Order (Post-Baseline Capture)](#staged-implementation-order-post-baseline-capture)
  - [Cross-Section Shared-File Harmonization Map](#cross-section-shared-file-harmonization-map)
- [1. SELinux `RefUnit` AVC, `isg_compute_t` Vulkan ICD Enforcing Friction, and Rocky 8/9/10 `InaccessiblePaths` Sandboxing](#1-selinux-refunit-avc-isg_compute_t-vulkan-icd-enforcing-friction-and-rocky-8910-inaccessiblepaths-sandboxing)
  - [1.1 Blocker 1A: `RefUnit` D-Bus SELinux Denial (`isgd_t` -> `isg_compute_unit_t:service start`)](#11-blocker-1a-refunit-d-bus-selinux-denial-isgd_t---isg_compute_unit_tservice-start)
  - [1.2 Blocker 1B: `isg_compute_t` & `isg-compute@.service` Vulkan ICD Enforcing Friction & Rocky 8/9/10 `InaccessiblePaths` Sandboxing](#12-blocker-1b-isg_compute_t--isg-computeservice-vulkan-icd-enforcing-friction--rocky-8910-inaccessiblepaths-sandboxing)
  - [1.3 Acceptance Gates & Mutation Verification Matrix (Section 1 Summary)](#13-acceptance-gates--mutation-verification-matrix-section-1-summary)
- [2. NVIDIA `RealGpu` 未知步长（`step_* = None`）与量化写回退拒绝缺陷修复设计](#2-nvidia-realgpu-未知步长step_--none与量化写回退拒绝缺陷修复设计)
  - [2.1 物理 NVIDIA 硬件完整故障链路（Exact Failure Trace）](#21-物理-nvidia-硬件完整故障链路exact-failure-trace)
  - [2.2 两阶段安全修复设计（绝不削弱外部修改保护）](#22-两阶段安全修复设计绝不削弱外部修改保护)
  - [2.3 单元测试、集成测试与变异验证规范（Unit + Integration + Mutation Tests）](#23-单元测试集成测试与变异验证规范unit--integration--mutation-tests)
- [3. NVIDIA Proprietary Vulkan ICD Boundary, Worker Resource Quotas, and `render`/`video` Group Compatibility](#3-nvidia-proprietary-vulkan-icd-boundary-worker-resource-quotas-and-rendervideo-group-compatibility)
  - [3.1 NVIDIA Proprietary Vulkan ICD Access Boundary](#31-nvidia-proprietary-vulkan-icd-access-boundary)
  - [3.2 Worker Process Resource Quotas](#32-worker-process-resource-quotas)
  - [3.3 `render` vs `video` Group Compatibility](#33-render-vs-video-group-compatibility)
  - [3.4 Verification Gates & Mutation-Test Matrix](#34-verification-gates--mutation-test-matrix)
- [4. Stress Runtime & Protocol Remediation Design](#4-stress-runtime--protocol-remediation-design)
  - [4.1 Bug A: `stress.status` / `stress.cancel` Blocked After GPU Loss or Replacement](#41-bug-a-stressstatus--stresscancel-blocked-after-gpu-loss-or-replacement)
  - [4.2 Bug B: Vulkan Timestamp `WAIT_BIT`, Tail-Batch 0-Tick Poisoning & 256 KiB Cache Residency](#42-bug-b-vulkan-timestamp-wait_bit-tail-batch-0-tick-poisoning--256-kib-cache-residency)
  - [4.3 Risk C: `EXIT_GRACE = 500 ms` Post-`Final` Process Exit, Cgroup Drain & D-Bus Reaping Race](#43-risk-c-exit_grace--500-ms-post-final-process-exit-cgroup-drain--d-bus-reaping-race)
  - [4.4 Gap D: `StressStatus::validate` Accepting Invalid `measurement` When Rate Fields Are `None`](#44-gap-d-stressstatusvalidate-accepting-invalid-measurement-when-rate-fields-are-none)
  - [4.5 Cross-Bug Implementation Order & Verification Matrix](#45-cross-bug-implementation-order--verification-matrix)
- [5. AMD 实机验收自动化、安全/打包一致性与测试盲区整改设计](#5-amd-实机验收自动化安全打包一致性与测试盲区整改设计)
  - [5.1 AMD 实机验收 CLI（`isgctl accept --hardware` 厂商感知与只读/压测分级模式）](#51-amd-实机验收-cliisgctl-accept---hardware-厂商感知与只读压测分级模式)
  - [5.2 D-Bus 与 `/run/isg-compute` 安全校验对齐（`crates/isgd/src/stress_physical04.rs`）](#52-d-bus-与-runisg-compute-安全校验对齐cratesisgdsrcstress_physical04rs)
  - [5.3 RPM `%pre` 与 DEB `postinst` 账户卫生一致性（`packaging/rpm/isg.spec`）](#53-rpm-pre-与-deb-postinst-账户卫生一致性packagingrpmisgspec)
  - [5.4 插件保留提供者黑名单（`crates/isg-telemetry-bus/src/plugin.rs:72-80`）](#54-插件保留提供者黑名单cratesisg-telemetry-bussrcpluginrs72-80)
  - [5.5 CI 与测试套件盲区闭环（5 项全覆盖）](#55-ci-与测试套件盲区闭环5-项全覆盖)
  - [5.6 落地实施顺序建议（原版 v0.4.0 实卡基线采证完成后）](#56-落地实施顺序建议原版-v040-实卡基线采证完成后)

---

## Executive Summary & Staged Implementation Order

Static code audit, SELinux/systemd policy review, and post-release contract verification of `v0.4.0` (`d1ff6b9`) identified five clusters of hardware-readiness blockers, confinement gaps, runtime/protocol defects, and CI/packaging blind spots that did not surface in mock-only hosted CI or pre-fix RC `42792ff` testing. Because `v0.4.0` (`d1ff6b9`) is immutable and stock `v0.4.0` physical baseline capture requires unmodified release receipts on physical NVIDIA and AMD GPUs first, this document consolidates the complete, self-contained remediation engineering designs across all five domains before any post-`v0.4.0` code commit is cut.

### Post-Release Findings Inventory

| Section | Core Defect / Gap Cluster | Severity | Baseline-Gating Split | Primary Modules / Files |
| --- | --- | --- | --- | --- |
| **§1** | `isgd_t -> isg_compute_unit_t:service start` SELinux `USER_AVC` on `RefUnit`; `isg_compute_t` Vulkan ICD Enforcing friction (`etc_t:lnk_file`, `PrivateTmp`, `proc_t`, `setsched`, `kcmp`); Rocky 8/9/10 `init_t` `mounton` & `InaccessiblePaths` regression guards | **Critical (1A)** / High (1B) | **Unconditional**: `1A` (`RefUnit` `start`), `1B.2` (`etc_t:lnk_file`), `1B.6` (`mounton` + static/runtime `InaccessiblePaths`). **Baseline-Evidence-Gated**: `1B.1` (`isg_compute_tmp_t`), `1B.3` (`proc_t`), `1B.4` (`self:process setsched`), `1B.5` (`SystemCallFilter=kcmp`). | `packaging/selinux/{isg.te,check-compute-policy.py}`, `packaging/systemd/isg-compute@.service`, `scripts/{test-installed-compute.py,test-package.sh}` |
| **§2** | Physical NVIDIA `RealGpu` reports `step_* = None`; `matches_readback()` collapses to `diff == 0`; `trials.rs:525-535` refuses rollback ownership on quantized writes, stranding dirty values on physical GPUs & locking `NeedsRecovery`; `accept.rs` `-1 MHz` guess, `== requested` hardcode, `power.write` `"verified: ..."` skip, & `verify()` transaction-ID plumbing | **Critical** | **Unconditional (post-baseline)**: Part 1 (`plausible_quantized_change` ownership attribution), `DeviceCaps::matches_readback` single source, `accept.rs` bounded downward ladder + `verify()` plumbing + `power.write` prefix fix, quantizing `public_nvml.c` fixture. **Baseline-Evidence-Gated**: Branch 2-ii typed `forward_readback` grid-snap probing only if fractional VBIOS steps appear. | `crates/isg-protocol/src/{device.rs,engine.rs}`, `crates/isg-nvml-hal/src/{transaction.rs,lib.rs}`, `crates/isgd/src/trials.rs`, `crates/isgctl/src/accept.rs`, `crates/isg-nvml-hal/tests/{fixtures/public_nvml.c,real_abi.rs}` |
| **§3** | Proprietary NVIDIA Vulkan ICD blocked by 6 confinement barriers (incl. `VK_ERROR_INITIALIZATION_FAILED -> WorkerExit` misclassification); missing worker cgroup quotas ([Compute Worker](V04-COMPUTE-WORKER.md) / [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md)); `render` vs `video` group compatibility on custom udev hosts | **High** | **Unconditional (post-baseline)**: Option A render-only core + `__GL_SHADER_DISK_CACHE=0`, Option C stage-split `classify_vk_discovery` + zero-AVC `/dev` probe, §3.3 opt-in `compute-video-group.conf` + `--allow-video-group`. **Baseline-Evidence-Gated**: §3.2 finalized `MemoryHigh`/`MemoryMax`/`TasksMax`/`CPUQuota`/`LimitNOFILE` numbers; §3.1 Option B opt-in `isg_nvidia_compute.pp` (`isg_compute_nv_t`, Sub-Tier B1 vs B2). | `packaging/systemd/isg-compute@.service`, `crates/isg-compute-worker/src/{fence.rs,device.rs}`, `packaging/rpm/isg.spec`, `packaging/deb/build.sh`, `scripts/test-installed-compute.py`, opt-in `packaging/selinux/isg_nvidia_compute.*` |
| **§4** | `stress.status`/`stress.cancel` blocked after GPU loss/replacement (`gpu04.rs:336-343` + `isgctl` `resolve()`); Vulkan missing `VK_QUERY_RESULT_WAIT_BIT`, tail-batch 0-tick `None` poisoning & 256 KiB cache residency; tight `EXIT_GRACE = 500 ms` + zero-retry D-Bus reaping; `StressStatus::validate` accepts invalid `measurement` when rates are `None` | **High** | **Unconditional (post-baseline)**: Gap D (`StressStatus::validate`), Bug A (`gpu04.rs` + `isgctl` `--binding` + mid-run disconnect IPC/E2E tests), Bug B Phase 1 (`WAIT_BIT` + tick sum + adaptive shrink), Risk C (`CLEAN_EXIT_GRACE = 2s` + `org.freedesktop.DBus.Properties.GetAll` + retry + thread drain). **Baseline-Evidence-Gated**: Bug B Phase 2 decoupled 16 MiB staging + 128 MiB VRAM working set. | `crates/isg-protocol/src/v04/validation.rs`, `crates/isgd/src/{gpu04.rs,stress_transport04.rs,stress_physical04.rs}`, `crates/isgctl/src/{v04.rs,args_v04.rs}`, `crates/isg-compute-worker/src/{vulkan.rs,buffers.rs,transport.rs,watchdog.rs}` |
| **§5** | `isgctl accept --hardware` NVML-only (fails on AMD); `stress_physical04.rs` loose `/run/isg-compute` mode & unpinned D-Bus peer; RPM `%pre` vs DEB `postinst` account-hygiene drift (`LK` vs `L`); missing `sim.scanner`/v0.4 entries in plugin denylist; 5 CI/test blind spots (2 `#[ignore]` tests, 2 silent non-root `isg-sim` tests, static systemd/shader/udev gates) | **High / Medium** | **Unconditional (post-baseline)**: All 5 items (§5.1–§5.5) are deterministic code, packaging, and CI parity improvements with zero speculative hardware assumptions. | `crates/isgctl/src/{accept.rs,v03.rs}`, `crates/isgd/src/{stress_physical04.rs,systemd_bus.rs,plugins/manager.rs}`, `packaging/rpm/isg.spec`, `packaging/deb/postinst`, `crates/isg-telemetry-bus/src/plugin.rs`, `packaging/udev/70-isg.rules`, `.github/workflows/linux.yml`, `scripts/{test-package.sh,test-ubi.sh,check-*.py}` |

### Staged Implementation Order (Post-Baseline Capture)

Execution strictly follows five sequential gates/stages so physical evidence always precedes speculative policy or sizing changes:

| Stage / Gate | Scope & Included Items | Target Release / Branch | Hard Entry & Exit Gates |
| --- | --- | --- | --- |
| **Gate 0 — Pre-Implementation Baseline** *(Current Branch)* | 1. Execute final `v0.4.0` (`d1ff6b9`) 4-machine Enforcing/systemd re-verification ([V04-FOUR-MACHINE-REVERIFICATION.md](V04-FOUR-MACHINE-REVERIFICATION.md)).<br>2. Execute **stock `v0.4.0` physical baseline capture** on unmodified `v0.4.0` (`d1ff6b9`) across physical NVIDIA & AMD GPUs ([V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)) to archive `ausearch` AVCs, NVML quantization tuples, worker `memory.peak`/`pids.peak`/`cpu.stat`, and `65536`/`65539` receipts. | Immutable `v0.4.0` (`d1ff6b9`) + docs-only tracking branch | **Zero code/policy edits** until 4-machine receipt & stock `v0.4.0` physical baseline receipts are archived. |
| **Stage 1 — Core Runtime, Protocol & Security Parity** | **§4.4** Gap D (`StressStatus::validate`) -> **§5.4** 10-provider plugin denylist + cross-crate guard -> **§2.2** NVIDIA quantized rollback ownership (`plausible_quantized_change`, `DeviceCaps::matches_readback`, quantizing `public_nvml.c` fixture) -> **§4.1** Bug A (`gpu04.rs` post-loss `status`/`cancel`, `isgctl --binding`, mid-run disconnect IPC/E2E) -> **§4.2** Bug B Phase 1 (`WAIT_BIT`, tick accumulation, adaptive shrink) -> **§3.1 Option C** (`classify_vk_discovery` + zero-AVC `/dev` probe) -> **§4.3 Risk C + §5.2** (`CLEAN_EXIT_GRACE = 2s`, `org.freedesktop.DBus.Properties.GetAll` + retry, worker thread drain, `/run/isg-compute` `0o700`+`gid==0`, shared `systemd_bus.rs` `SO_PEERCRED` + `OwnedUniqueName`). | Post-`v0.4.0` (`v0.4.1` candidate) | `cargo test --locked --workspace` + all Stage 1 mutation tests (`M1–M7`, `A1–A3`, `B1–B3`, `C1–C3`, `D1–D3`, §5.2/§5.4 mutations) pass `break -> fail -> restore -> pass`; zero `GpuObservation::validate` or `isg-sim` retention regressions. |
| **Stage 2 — Unconditional SELinux, Packaging, AMD CLI & CI Blind-Spot Closures** | **§1.1 (`1A`) + §1.2.3 (`1B.2`) + §1.2.7 (`1B.6`)** (`isg.te` `1.2 -> 1.3`: `RefUnit` `service start`, `etc_t:lnk_file`, `init_t` `mounton`, `RefUnit` GC-pinning & direct-`StartUnit` tests, `test-package.sh` `restart`/`managed` + `steady` audit windows) -> **§3.1 Option A hygiene + §3.3** (`__GL_SHADER_DISK_CACHE=0`, `/usr/share/isg/compute-video-group.conf`, `--allow-video-group`) -> **§5.3** RPM `%pre` / DEB `postinst` parity (`LK`/`L`, local `files` NSS, `test-rpm-pre-hygiene.sh`) -> **§5.5.1–§5.5.5** CI closures (`software_readback_bit_error`, `packaged_scope_*`, root `isg-sim` tests, unified `scripts/check-systemd-units.py`, `scripts/check-shader.py`, `70-isg.rules` `0x1002`/`0x12*` + `check-udev-rules.py`) -> **§5.1 + §2.2 (3)** unified vendor-aware `isgctl accept --hardware` / `--readonly` / `--stress-work` + [HARDWARE-ACCEPTANCE.md](HARDWARE-ACCEPTANCE.md). | Post-`v0.4.0` (`v0.4.1` candidate) | Offline EL8/9/10 `check-compute-policy.py`, Rocky 8 native `checkmodule`, full GitHub Actions matrix (incl. Ubuntu VM + Rocky container hygiene), and all §1/§3/§5 mutation tests pass. |
| **Stage 3 — Baseline-Evidence-Gated Policy, Quotas, Large Working-Set & Optional NVIDIA Overlay** | Apply **only** items empirically justified by archived stock `v0.4.0` physical baseline receipts:<br>• **§1.2.2 / §1.2.4 / §1.2.5 / §1.2.6** (`1B.1` `isg_compute_tmp_t`, `1B.3` narrow `proc_t`, `1B.4` `self:process setsched`, `1B.5` post-`~@debug` `SystemCallFilter=kcmp`) — strictly minimal subset matching actual baseline AVCs/`ENOSYS`.<br>• **§3.2** Finalized systemd cgroup quotas (`MemoryHigh`, `MemoryMax`, `MemorySwapMax=0`, `TasksMax`, `CPUQuota`, `LimitNOFILE`) calibrated from baseline `memory.peak`/`pids.peak`/`cpu.stat`.<br>• **§4.2 Bug B Phase 2** Decoupled 16 MiB host staging + up to 128 MiB `DEVICE_LOCAL` VRAM working set on `Target::Physical` (co-calibrated with §3.2 `MemoryMax`).<br>• **§2.2 Branch 2-ii** Typed `forward_readback` grid-snap probing (only if baseline receipts find non-standard/fractional VBIOS steps).<br>• **§3.1 Option B** Opt-in `isg_nvidia_compute.pp` (`isg_compute_nv_t`, priority 210) + `compute-nvidia-proprietary.conf` (Sub-Tier B1 preferred; B2 only if baseline receipts prove MDWE/`execmem` failure; built only if product scope requires proprietary-driver NVIDIA `vulkan_hardware` stress). | `v0.4.1` (tight baseline-gated items) or `v0.4.2` (optional Option B / Phase 2) | Every enabled item backed by cited stock `v0.4.0` baseline receipt entry + offline/live policy verification + mutation test (`break -> fail -> restore -> pass`). |
| **Gate F — Release Candidate & Post-Remediation Physical Re-Verification** | 1. Full 4-machine Enforcing/systemd rehearsal (`scripts/rehearse-v04.py`: Rocky 8.10 / 9.9 / 10.3 Enforcing + Ubuntu 24.04 `--systemd`) with `0 AVC / 0 USER_AVC` in all runtime windows.<br>2. **Post-remediation physical GPU re-verification** on AMD (RADV) & NVIDIA hardware with rebuilt packages confirming `passed: true`, calibrated bandwidth, clean quantized rollback, clean `RefUnit`/`UnrefUnit` exit, and `0 AVC / 0 USER_AVC`. | Release tag (`v0.4.1`+) | Zero broken invariants, zero unverified mutations, complete redacted receipts archived. |

### Cross-Section Shared-File Harmonization Map

Five files/components are touched by more than one section below. Implementers must apply their designs as one coordinated change per file:

1. **`crates/isgd/src/stress_physical04.rs`** (**§1.1** + **§4.3** + **§5.2**): Keep `RefUnit`/`UnrefUnit` with explicit `tracing::warn!` on failure (§1.1.4), switch `try_exit()` to 2-call `ActiveState` + `org.freedesktop.DBus.Properties.GetAll(SERVICE)` (via `zbus::fdo::PropertiesProxy` or a `zbus::Proxy` bound to `"org.freedesktop.DBus.Properties"` pinned to `owner` + `object`, never on the `org.freedesktop.systemd1.Service` interface proxy) returning `ExitProbe::{Running, Exited(bool), TransientBusError}` under `BUS_WAIT = 1_000 ms` (§4.3), enforce strict `/run/isg-compute` `0o700`+`gid==0` & worker `gid` checks, and route all systemd D-Bus proxies through shared `crates/isgd/src/systemd_bus.rs` (`SO_PEERCRED` + `OwnedUniqueName` pinning, §5.2).
2. **`crates/isgctl/src/accept.rs`** (**§2.2 (3)** + **§5.1**): Section 5.1 adds the `gpu.inventory` vendor-aware router, `--readonly`/`--stress-work` options, and 7-step AMD v0.4 pipeline; when the selected device is NVIDIA (and not `--readonly`), it delegates directly into Section 2.2's hardened 6-step NVML path (bounded downward step ladder + `verify()` transaction-ID plumbing + `power.write` `"verified: ..."` prefix handling + `DeviceCaps::matches_readback` + independent snapshot comparison against `observed`).
3. **`packaging/systemd/isg-compute@.service`** (**§1.2.6** + **§3.1** + **§3.2**): Unconditionally add `__GL_SHADER_DISK_CACHE=0` to `Environment=` (§3.1 Option A); add baseline-calibrated cgroup quotas (`MemoryAccounting`/`TasksAccounting`/`CPUAccounting`, `MemoryHigh`, `MemoryMax`, `MemorySwapMax=0`, `TasksMax`, `CPUQuota`, `LimitNOFILE`, §3.2); and append post-`~@debug` `SystemCallFilter=kcmp` **only** if stock `v0.4.0` physical baseline receipts require it (§1.2.6). Core unit remains strictly render-node-only (`renderD128..191`, `MemoryDenyWriteExecute=yes`).
4. **`packaging/selinux/isg.te` & `packaging/selinux/check-compute-policy.py`** (**§1.1** + **§1.2** + **§3.1**): Bump `module isg 1.2;` -> `1.3;` once in Stage 2 for unconditional `1A` (`isg_compute_unit_t:service start`), `1B.2` (`etc_t:lnk_file`), and `1B.6` (`init_t` `mounton` checks); keep `1B.1`/`1B.3`/`1B.4` strictly baseline-evidence-gated; and if §3.1 Option B is adopted in Stage 3, isolate all `xserver_misc_device_t` / `proc_t` / optional `execmem` rules inside standalone opt-in `isg_nvidia_compute.pp` (`isg_compute_nv_t`, with `role system_r types isg_compute_nv_t;`) while sharing `isg.te:236-238,244-245,252,269-277` via attribute `isg_compute_hw_domain` so base `isg_compute_t` stays unchanged.
5. **Unified Static Systemd Unit Gate** (**§1.2.7** + **§3.2** quota checks + **§5.5.3**): Consolidate all static systemd unit assertions into a single zero-dependency script **`scripts/check-systemd-units.py`** paired with its mutation test **`tests/test_check_systemd_units.py`** (invoked in `linux.yml`, `packaging/rpm/isg.spec:%check`, `packaging/deb/build.sh`, and `scripts/test-package.sh`), covering every invariant from §1.2.7 (`CollectMode`, `BindsTo`/`After`, `TemporaryFileSystem=/run:ro`, `InaccessiblePaths` with `-` prefix, `renderD128..191` pairs, `SystemCallFilter` ordering), §3.1 (`__GL_SHADER_DISK_CACHE=0`), §3.2 (post-baseline quota directives and bounds), and §5.5.3 (systemd list-reset semantics & `isg-compute.socket` modes).

---

## 1. SELinux `RefUnit` AVC, `isg_compute_t` Vulkan ICD Enforcing Friction, and Rocky 8/9/10 `InaccessiblePaths` Sandboxing

### 1.1 Blocker 1A: `RefUnit` D-Bus SELinux Denial (`isgd_t` -> `isg_compute_unit_t:service start`)

#### 1.1.1 Root Cause & Failure Chain (`v0.4.0` / `d1ff6b9`)

- **Call site**: `crates/isgd/src/stress_physical04.rs:296-299` calls `org.freedesktop.systemd1.Manager.RefUnit(name)` on the newly socket-activated `isg-compute@<instance>.service` during `scoped_connection()`, paired with `UnrefUnit(name)` in `PhysicalScope::release()` (`stress_physical04.rs:373-379`).
- **PID 1 SELinux enforcement (systemd 239 / 252 / 257)**: Across Rocky 8 (systemd 239), Rocky 9 (systemd 252), and Rocky 10 (systemd 257), systemd's `method_ref_unit()` -> `bus_unit_method_ref()` executes `mac_selinux_unit_access_check(u, message, "start", reterr_error)` against the unit fragment label (`isg_compute_unit_t` on `/usr/lib/systemd/system/isg-compute@.service`, `packaging/selinux/isg.fc:8`). By contrast, `UnrefUnit` checks `"stop"`.
- **Policy mismatch**:
  - `packaging/selinux/isg.te:243` grants only `allow isgd_t isg_compute_unit_t:service { status stop };` (omitting `start`, unlike `isg_plugin_unit_t` at `isg.te:154`).
  - `packaging/selinux/check-compute-policy.py:53` explicitly enforces `(BROKER, UNIT, "service", "status stop", "start reload enable disable")`.
- **Observed failure on Enforcing EL8/9/10 hardware hosts**:
  1. `isgd` (`isgd_t`) connects to `/run/isg-compute/worker.sock`, authenticates `Hello #1`, `GetUnitByPID`, `Id`, `MainPID`, and pinned cgroup (`stress_physical04.rs:267-293`).
  2. `manager.call("RefUnit", &name)` (`L296-299`) is rejected by PID 1 with `org.freedesktop.DBus.Error.AccessDenied` and logs a kernel/D-Bus `USER_AVC` (`avc: denied { start } scontext=system_u:system_r:isgd_t:s0 tcontext=system_u:object_r:isg_compute_unit_t:s0 tclass=service`), violating the zero-AVC audit gate.
  3. `stress_physical04.rs:299` wraps the `zbus::Error` in `io::Error::other`, which `stress_transport04.rs:107-118` (`physical_start_failure`) maps to `TerminationReason::Unsupported` — silently masking an Enforcing policy block as hardware unavailability.
- **Why v0.4.0 CI and RC `42792ff` missed it**: `scripts/test-installed-compute.py:145-169` runs as `root` (`unconfined_t`) and polls `systemctl show` without calling `RefUnit`; `stress_physical04.rs:420-437` (`packaged_scope_confirms_clean_exit_without_dispatching_gpu_work`) is `#[ignore]` and also runs outside `isgd_t`.

#### 1.1.2 Design Alternatives Analysis (systemd 239 / 252 / 257 & Security Trade-Offs)

| Dimension | Option A: Remove `RefUnit`/`UnrefUnit` from `stress_physical04.rs` | Option B (Recommended): Keep `RefUnit`/`UnrefUnit` + Narrow `isg_compute_unit_t:service start` |
| --- | --- | --- |
| **Post-exit unit retention (`CollectMode=inactive-or-failed`)** | **Broken (race to false `WorkerExit`).** `isg-compute@.service:5` sets `CollectMode=inactive-or-failed` and `Accept=yes` instances have no inbound unit dependency. The instant `isg-compute-worker` exits after writing `WorkerEvent::Final` (`transport.rs:322-325`), PID 1 enqueues `unit_add_to_gc_queue()` and frees the `Unit` before `isgd`'s 10 ms `POLL` loop (`stress_transport04.rs:19,277`) queries D-Bus. On systemd 239/252/257, querying a GC'd template instance either reloads a fresh never-run unit with `ExecMainCode == 0` (`!= CLD_EXITED (1)`) or returns `NoSuchUnit`. Both cause `try_exit()` (`stress_physical04.rs:332-340`) to return `Some(false)` -> `stress04.rs:308-312` flips clean `Completed` to `WorkerExit` (`passed: false`). | **Deterministic across systemd 239, 252, and 257.** `RefUnit` registers `isgd`'s per-run D-Bus connection in `u->refs` (`sd_bus_track`), forcing `unit_may_gc() == false` across worker exit so `ActiveState`, `ExecMainCode`, `ExecMainStatus`, and `Result` remain intact regardless of exit speed or polling latency. |
| **Option A sub-variants evaluated** | (A1) **`RemainAfterExit=yes`**: breaks `test-installed-compute.py:165` (expects `inactive`/`failed` on disconnect), requires explicit `StopUnit` on every run, and leaks active instances toward `isg-compute.socket`'s `MaxConnections` (default 64) for up to `RuntimeMaxSec=61min` if `isgd` crashes. (A2) **`CollectMode=inactive`**: still GCs passing exit-0 (`inactive`) runs immediately while leaking failed units. (A3) **`PropertiesChanged` signal subscription**: systemd 239 emits invalidated-property notifications without guaranteeing inline `ExecMainCode`/`ExecMainStatus`/`Result` payloads, forcing a racy `Get` against a GC'd unit. (A4) **Drop systemd exit verification**: violates `docs/V04-DAEMON.md:55,69` (`isgd` is not parent of worker, so `waitid(P_PIDFD)` returns `ECHILD`; cannot distinguish clean `exit(0)` from post-`Final` `SIGSEGV`/`oom-kill`). | None needed. Per-run D-Bus connection auto-drops the `sd_bus_track` ref on `UnrefUnit` or broker crash, letting `CollectMode=inactive-or-failed` immediately GC the unit with zero leaks. |
| **Attack-surface delta** | Zero SELinux change, but cannot satisfy Section 5 pass-criterion exit verification reliably on systemd 239/252/257. | Adds **only** `service { start }` for `isgd_t` on the single read-only vendor template type `isg_compute_unit_t` (`/usr/lib/systemd/system/isg-compute@.service`). Quantified below. |

#### 1.1.3 Quantified Security Attack-Surface Analysis of Option B

Granting `allow isgd_t isg_compute_unit_t:service { start status stop };` exposes exactly two additional PID 1 D-Bus classes to a compromised `isgd_t` (note `isgd_t` already has `{ start stop status }` on `isg_plugin_unit_t` at `isg.te:154` and `connectto` on `/run/isg-compute/worker.sock` at `isg.te:232-237`):

1. **Direct `StartUnit` / `RestartUnit` on `isg-compute@<inst>.service`**:
   - **Fails closed before any hardware/Vulkan code executes.** `isg-compute@.service:13` runs `/usr/libexec/isg/isg-compute-worker --systemd-socket` under `User=isg-compute`, `SELinuxContext=isg_compute_t`, empty capabilities, and full mount/seccomp sandboxing.
   - Without socket activation from `isg-compute.socket`, PID 1 passes no `LISTEN_FDS`/`LISTEN_PID` and no fd 3. `crates/isg-compute-worker/src/transport.rs:367-418` (`activated_stream()`) rejects missing `LISTEN_PID == getpid()` or `LISTEN_FDS != "1"` (`L371-378`) — and even if fd 3 existed, checks `AF_UNIX` + `SOCK_STREAM` + `peer_addr()` + `SO_PEERCRED.uid == 0` (`L379-417`). The worker exits immediately with status `1` before loading `libvulkan` or touching `/dev/dri/renderD*`, and `CollectMode=inactive-or-failed` immediately collects it.
   - Spawn-rate abuse adds no new DoS vector beyond `isgd_t`'s existing `connectto` permission on `/run/isg-compute/worker.sock`.
2. **`SetUnitProperties` on `isg-compute@<inst>.service` (`bus_unit_method_set_properties` also checks `"start"`)**:
   - Cannot modify `ExecStart`, `User`, `Group`, `SELinuxContext`, `PrivateDevices`, `BindPaths`, `InaccessiblePaths`, `TemporaryFileSystem`, `SystemCallFilter`, or `NoNewPrivileges` on an existing non-transient unit; only runtime-mutable cgroup properties (e.g. `MemoryMax`, `CPUQuota`, `DevicePolicy`/`DeviceAllow`) are reachable.
   - Even if a compromised `isgd_t` relaxed `DevicePolicy`/`DeviceAllow` via `SetUnitProperties`, **three independent confinement layers still block device escape**: (a) `PrivateDevices=yes` + literal `renderD128..191` bind mounts exclude `/dev/nvidiactl`, `/dev/kfd`, `/dev/mem`, and `/dev/dri/card*` from the worker's mount namespace and `CapabilityBoundingSet=` denies `CAP_MKNOD`; (b) SELinux `isg_compute_t` allows only `dri_device_t:chr_file` (`allowxperm ioctl 0x6400-0x64ff`), denying `xserver_misc_device_t`, `memory_device_t`, `cpu_device_t`, and HSA/KFD devices (`check-compute-policy.py:95-97,210-211,269-270`); (c) `isgd_t` itself already holds higher host GPU privileges (`CAP_SYS_ADMIN`, `xserver_misc_device_t`, `isg.te:210-215`).
3. **Preserved hard denials**:
   - `isgd_t -> isg_compute_unit_t:service`: `reload`, `enable`, `disable` remain **explicitly denied**.
   - `isgd_t -> isg_compute_unit_t:file`: `open`, `read`, `write` remain **explicitly denied** (new explicit assertion in `check-compute-policy.py`).
   - `isgd_t -> systemd_unit_file_t:service` (`start stop status` denied) and `isgd_t -> isgd_unit_t:service` (`start stop` denied) remain unchanged (`check-compute-policy.py:54-55`).
   - `isg.fc:8` and `check-compute-policy.py:240-241` guarantee `/etc/systemd/system/isg-compute@*.service` overrides never inherit `isg_compute_unit_t`.

#### 1.1.4 Recommended Choice & Exact Diff Sketch (Blocker 1A)

**Recommendation**: Adopt **Option B** (keep `RefUnit`/`UnrefUnit` in `stress_physical04.rs`; grant narrow `start` on `isg_compute_unit_t:service` to `isgd_t`; add explicit `RefUnit` GC-pinning and direct-`StartUnit` fail-closed tests). *(Note: D-Bus `SO_PEERCRED`/`OwnedUniqueName` pinning and `/run/isg-compute` `0o700`+`gid==0` parity in `stress_physical04.rs` are designed in Section 5 and compose cleanly with Option B.)*

1. **`packaging/selinux/isg.te` (L240-243)**:
   ```diff
   -# The system bus checks status/stop using the vendor template's file label.
   -# isgd authenticates SCM_CREDENTIALS, MainPID, instance name and pinned cgroup
   -# before using the unit reference or signalling the retained pidfd.
   -allow isgd_t isg_compute_unit_t:service { status stop };
   +# PID 1 checks service:start for Manager.RefUnit (required to retain ExecMainCode/
   +# ExecMainStatus/Result across CollectMode=inactive-or-failed on fast worker exit)
   +# and service:stop for UnrefUnit/StopUnit. Direct StartUnit without socket fd 3
   +# fails closed in isg-compute-worker's LISTEN_FDS=1 / SO_PEERCRED check.
   +allow isgd_t isg_compute_unit_t:service { start status stop };
   ```
   *(Bump module version header `module isg 1.2;` -> `module isg 1.3;` on the post-v0.4.0 remediation branch.)*
2. **`packaging/selinux/check-compute-policy.py` (L53)**:
   ```diff
   -        (BROKER, UNIT, "service", "status stop", "start reload enable disable"),
   +        (BROKER, UNIT, "service", "start status stop", "reload enable disable"),
   +        (BROKER, UNIT, "file", "", "open read write"),
   ```
3. **`scripts/test-installed-compute.py`** (add two deterministic checks using `busctl`/Python D-Bus or `gdbus` on the system bus — keeping zero third-party deps beyond stdlib/`dbus` already installed on test hosts):
   - **Check A (`RefUnit` GC-pinning & clean exit evidence)**: After verifying active `MainPID` (`L153-155`), call `org.freedesktop.systemd1.Manager.RefUnit(unit)` on a dedicated bus connection before closing `stream`; after worker exits (`start_ticks` gone + `200 ms` hold window where unreferenced `CollectMode=inactive-or-failed` would GC the unit), read `ActiveState`, `ExecMainCode`, `ExecMainStatus`, `Result` via D-Bus and assert `("inactive", 1, 0, "success")`; then call `UnrefUnit(unit)` and confirm `ActiveState == "inactive"` / `MainPID == "0"`.
   - **Check B (Direct `StartUnit` fail-closed proof)**: Call `RefUnit("isg-compute@direct-start-probe.service")` + `StartUnit("isg-compute@direct-start-probe.service", "replace")`; poll until `ActiveState in ("inactive", "failed")` (timeout 5 s), assert `ExecMainCode == 1` (`CLD_EXITED`), `ExecMainStatus != 0`, `Result == "exit-code"`, zero live PIDs, and `isg-compute.socket` remains `active`; then `UnrefUnit` so PID 1 GCs the probe unit.
4. **Optional diagnostic clarity in `crates/isgd/src/stress_physical04.rs:296-299`**: Keep `RefUnit` fail-closed, and log explicit `tracing::warn!(unit = %name, %error, "RefUnit rejected by systemd")` on `RefUnit` error before returning `io::Error::other` so Enforcing rejections are immediately distinguishable in `journalctl -u isgd.service` instead of looking identical to a missing socket.

#### 1.1.5 Mutation Tests (Blocker 1A)

- **1A-M1 (Policy regression — missing `start`)**: Revert `isg.te:243` to `{ status stop }`, rebuild `isg.pp` -> run `check-compute-policy.py` (both offline `--policy` and live Enforcing) -> **MUST FAIL** with `isgd_t -> isg_compute_unit_t:service missing=['start']`. Restore `{ start status stop }` -> **MUST PASS** (and live Enforcing `isgd` physical dispatch produces 0 `USER_AVC`).
- **1A-M2 (Over-broad privilege guard)**: Temporarily add `reload` to `isg.te:243` (or `allow isgd_t systemd_unit_file_t:service start;` or `allow isgd_t isg_compute_unit_t:file read;`) -> run `check-compute-policy.py` -> **MUST FAIL** with `unexpectedly allowed=[...]`. Restore -> **MUST PASS**.
- **1A-M3 (`RefUnit` GC-pinning guard)**: In `test-installed-compute.py`, temporarily comment out the `RefUnit` call while keeping the post-disconnect 200 ms hold + `ExecMainCode == 1` check -> **MUST FAIL** (`ExecMainCode == 0` after unit GC/reload). Restore `RefUnit` -> **MUST PASS**.
- **1A-M4 (Direct `StartUnit` fail-closed guard)**: In a disposable VM, temporarily add a drop-in overriding `ExecStart=/bin/true` on `isg-compute@direct-start-probe.service` -> Check B in `test-installed-compute.py` **MUST FAIL** (`ExecMainStatus == 0`, `Result == "success"`). Remove drop-in -> **MUST PASS** (`ExecMainStatus != 0`, `Result == "exit-code"`).

---

### 1.2 Blocker 1B: `isg_compute_t` & `isg-compute@.service` Vulkan ICD Enforcing Friction & Rocky 8/9/10 `InaccessiblePaths` Sandboxing

#### 1.2.1 Evidence-Gating Discipline (Stock `v0.4.0` Baseline-First vs Unconditional Hygiene)

To prevent speculative policy widening before physical GPU evidence exists, Blocker 1B items are split strictly into:
- **Track U (Unconditional hygiene & regression guards — safe before/regardless of physical baseline capture)**:
  - `etc_t:lnk_file { getattr read }` for `isg_compute_t` (1B.2)
  - Rocky 8/9/10 `init_t` `mounton` policy check + static & runtime `InaccessiblePaths` / `TemporaryFileSystem=/run:ro` regression suite (1B.6)
- **Track G (Strictly baseline-receipt-gated — apply ONLY the exact minimal rule proven necessary by stock `v0.4.0` Enforcing `ausearch -m AVC,USER_AVC` / `journalctl` / `strace` receipts on real AMD RADV / NVIDIA cards)**:
  - Dedicated `isg_compute_tmp_t` private temp type (1B.1)
  - Narrow `proc_t` read-only file access without directory enumeration (1B.3)
  - Self-only `isg_compute_t self:process setsched` (1B.4)
  - Post-`~@debug` `SystemCallFilter=kcmp` allowlist (1B.5)

*(Never use `dontaudit` to silence runtime Vulkan ICD AVCs; either suppress the unneeded ICD behavior cleanly via environment/config or grant the minimal auditable permission with explicit negative assertions in `check-compute-policy.py`.)*

---

#### 1.2.2 Item 1B.1: `PrivateTmp=yes` — Dedicated `isg_compute_tmp_t` vs `tmp_t`/`tmpfs_t` *(Track G: Baseline-Gated)*

- **Current state**: `isg-compute@.service:30-31` sets `PrivateTmp=yes` and `Environment=XDG_CACHE_HOME=/tmp MESA_SHADER_CACHE_DISABLE=true`. On EL8/9/10 targeted policy, systemd's private `/tmp` bind mount inherits host `/tmp`'s **`tmp_t`** label. However, `isg.te` never requires `tmp_t` and only allows `tmpfs_t:dir { getattr search }` (`isg.te:269`).
- **Why blanket `tmp_t` / `tmpfs_t` write is rejected**: Granting `allow isg_compute_t tmp_t:file { create open read write ... }` violates defense-in-depth — if a mount namespace fails or an operator tests outside `PrivateTmp`, `isg_compute_t` could read/tamper with unrelated host `tmp_t` files.
- **Minimal auditable design (dedicated `isg_compute_tmp_t`)**:
  - If stock `v0.4.0` baseline receipts show only `stat("/tmp")` / search AVCs (zero writes), grant only `allow isg_compute_t tmp_t:dir { getattr search };` and stop.
  - If stock `v0.4.0` baseline receipts show legitimate ICD temporary/cache file writes inside `PrivateTmp` (or `memfd_create` on `tmpfs_t:file`), introduce a dedicated non-executable private temp type `isg_compute_tmp_t` using EL8 `checkmodule -M -m` raw TE syntax:
    ```selinux
    # In require { ... }:
    attribute tmpfile;
    type tmp_t;

    # Dedicated worker-only private temp type (non-executable):
    type isg_compute_tmp_t, file_type, tmpfile, non_security_file_type, non_auth_file_type;

    # Auto-label all worker-created entries under PrivateTmp's /tmp (and memfd ONLY if baseline receipts require tmpfs_t):
    type_transition isg_compute_t tmp_t:dir isg_compute_tmp_t;
    type_transition isg_compute_t tmp_t:file isg_compute_tmp_t;
    # Conditional on baseline memfd_create AVC receipt only:
    # type_transition isg_compute_t tmpfs_t:file isg_compute_tmp_t;

    allow isg_compute_t tmp_t:dir { add_name getattr open read remove_name search write };
    allow isg_compute_t isg_compute_tmp_t:dir { add_name create getattr open read remove_name rmdir search setattr write };
    allow isg_compute_t isg_compute_tmp_t:file { append create getattr lock map open read rename setattr unlink write };
    # Explicit PID 1 teardown for PrivateTmp=yes cleanup on worker exit (incl. dir:write for nested subdirs, cf. isg.te:98):
    allow init_t isg_compute_tmp_t:dir { getattr open read remove_name rmdir search write };
    allow init_t isg_compute_tmp_t:file { getattr unlink };
    ```
  - **Hard negative invariants enforced in `check-compute-policy.py`**:
    - `TRANSITIONS` includes `(HARDWARE, "tmp_t", "dir", None, "isg_compute_tmp_t")` and `(HARDWARE, "tmp_t", "file", None, "isg_compute_tmp_t")` (plus `tmpfs_t:file` if enabled).
    - `(HARDWARE, "tmp_t", "file", "", "append create execute map open read rename unlink write")` — **zero** access to foreign `tmp_t` files!
    - `(HARDWARE, "tmpfs_t", "file", "", "append create execute map open read rename unlink write")` — **zero** access to foreign `tmpfs_t` files!
    - `(HARDWARE, "isg_compute_tmp_t", "file", "append create getattr lock map open read rename setattr unlink write", "execute execute_no_trans")` — **no W+X / exec from `/tmp`**, reinforcing `MemoryDenyWriteExecute=yes`!
    - `(SIMULATOR, "isg_compute_tmp_t", "file", "", "create open read write")` and `(SIMULATOR, "tmp_t", "dir", "", "add_name remove_name write")` — simulator stays strictly `/tmp`-free.
    - `(MANAGER, "isg_compute_tmp_t", "file", "getattr unlink", "")` and `(MANAGER, "isg_compute_tmp_t", "dir", "remove_name rmdir write", "")` — guarantees zero `init_t` AVCs during `PrivateTmp=yes` cleanup.
  - *(Note for baseline capture: also check whether EL8 Mesa 23.1 honors `MESA_SHADER_CACHE_DISABLE=true` cleanly or still probes legacy `MESA_GLSL_CACHE_DISABLE=true` before expanding policy.)*

---

#### 1.2.3 Item 1B.2: `etc_t:lnk_file` Read for `isg_compute_t` *(Track U: Unconditional Hygiene)*

- **Current state**: `isg.te:270-272` grants `isg_compute_t` `etc_t:dir { getattr open read search }` and `etc_t:file { getattr open read }`, but omits `etc_t` from `lnk_file { getattr read }` (unlike `isgd_t` at `isg.te:189`). Symlinked `/etc/vulkan/icd.d/*.json`, `/etc/vulkan/implicit_layer.d/*.json`, `/etc/drirc`, or `/etc/localtime` currently rely on unasserted base `domain` policy rules.
- **Minimal diff**:
  - `packaging/selinux/isg.te:272`:
    ```diff
    -allow isg_compute_t { usr_t sysfs_t udev_var_run_t }:lnk_file { getattr read };
    +allow isg_compute_t { etc_t usr_t sysfs_t udev_var_run_t }:lnk_file { getattr read };
    ```
  - `packaging/selinux/check-compute-policy.py`:
    ```python
    (HARDWARE, "etc_t", "lnk_file", "getattr read", ""),
    (HARDWARE, "etc_t", "file", "getattr open read", "append create setattr unlink write"),
    ```
- **Security impact**: Zero escalation (`isg_compute_t` already reads `etc_t:{dir,file}`; symlink targets labeled `shadow_t`, `passwd_file_t`, `isgd_conf_t`, `isg_plugin_input_t` remain independently denied by target-type MAC).

---

#### 1.2.4 Item 1B.3: `proc_t` Read (`/proc/cpuinfo`, `/proc/meminfo`, `/proc/stat`) *(Track G: Baseline-Gated)*

- **Current state**: `isg.te` grants zero `proc_t` rules to `isg_compute_t` (relying solely on base `domain`). Real Mesa RADV / LLVM / ACO / Vulkan loader paths read `/proc/cpuinfo`, `/proc/meminfo`, and `/proc/stat` (all labeled `proc_t:file` on EL8/9/10) for CPU ISA detection, core count, and host memory budget heuristics.
- **Minimal diff (apply ONLY if stock `v0.4.0` baseline receipts record `isg_compute_t -> proc_t` AVC)**:
  - `packaging/selinux/isg.te`:
    ```selinux
    # Vulkan ICDs probe CPU/memory topology via /proc/cpuinfo and /proc/meminfo.
    # Omit proc_t:dir { open read } so the worker cannot enumerate foreign PIDs.
    allow isg_compute_t proc_t:dir { getattr search };
    allow isg_compute_t proc_t:file { getattr open read };
    ```
  - `packaging/selinux/check-compute-policy.py`:
    ```python
    (HARDWARE, "proc_t", "dir", "getattr search", "open read add_name write"),
    (HARDWARE, "proc_t", "file", "getattr open read", "append setattr write"),
    (HARDWARE, BROKER, "dir", "", "search open read"),
    (HARDWARE, MANAGER, "dir", "", "search open read"),
    (HARDWARE, "isg_sim_t", "dir", "", "search open read"),
    (HARDWARE, "isg_plugin_t", "dir", "", "search open read"),
    (SIMULATOR, "proc_t", "file", "", "append setattr write"),
    ```
- **Compatibility note**: Do **not** use `ProcSubset=pid` (hides `/proc/cpuinfo` and breaks Mesa, and is unsupported on systemd 239) or `ProtectProc=invisible` (unsupported on systemd 239). Denying `proc_t:dir { open read }` plus denying cross-domain `/proc/<pid>` (`isgd_t`, `init_t`, `isg_sim_t`, `isg_plugin_t`) works uniformly across Rocky 8/9/10.

---

#### 1.2.5 Item 1B.4: `self:process setsched` for `isg_compute_t` *(Track G: Baseline-Gated)*

- **Current state**: `isg.te:265` grants `allow isg_compute_domain self:process { fork getattr getsched sigchld };` (omitting `setsched`). Mesa's `util_queue` thread pool (RADV shader compile and `amdgpu_cs` threads) calls `setpriority()` / `sched_setscheduler(SCHED_BATCH|SCHED_IDLE)` to **lower** worker thread priority. Linux `security_task_setnice()` / `security_task_setscheduler()` enforce SELinux `self:process setsched` even for priority reduction — so even when Mesa ignores `EACCES`, the kernel logs a fatal `AVC` that breaks `test-package-audit.py`'s 0-AVC invariant.
- **Minimal diff (apply ONLY if stock `v0.4.0` baseline receipts record `isg_compute_t -> self:process setsched` AVC)**:
  - Add `setsched` to `require { class process { ... }; }` at `packaging/selinux/isg.te:14` (required for raw TE `checkmodule -M -m` compilation):
    ```diff
    -    class process { transition fork getattr getcap getsched signal signull sigkill sigchld };
    +    class process { transition fork getattr getcap getsched setsched signal signull sigkill sigchld };
    ```
  - Keep `isg.te:265` (`isg_compute_domain`) unchanged so `isg_compute_sim_t` never gains `setsched`.
  - Add to the `isg_compute_t`-only block (`isg.te:267+`):
    ```selinux
    # Mesa util_queue lowers shader/CS thread priority (SCHED_BATCH / positive nice).
    # CapabilityBoundingSet= (no CAP_SYS_NICE) and RestrictRealtime=yes prevent
    # realtime scheduling or priority elevation.
    allow isg_compute_t self:process setsched;
    ```
  - Add `sys_nice` to `check-compute-policy.py:89` denied capabilities (`dac_override kill net_admin sys_admin sys_module sys_nice sys_ptrace sys_rawio`) and **replace** the shared `(worker, worker, "process", "fork", "setexec dyntransition")` line at `packaging/selinux/check-compute-policy.py:88` (do not duplicate it) with split hardware/simulator assertions:
    ```python
    (HARDWARE, HARDWARE, "process", "fork setsched", "setexec dyntransition ptrace"),
    (SIMULATOR, SIMULATOR, "process", "fork", "setsched setexec dyntransition ptrace"),
    (HARDWARE, BROKER, "process", "", "setsched signal sigkill ptrace"),
    (HARDWARE, MANAGER, "process", "", "setsched signal sigkill ptrace"),
    ```
- **Privilege containment proof**: Realtime scheduling (`SCHED_FIFO`/`SCHED_RR`/`SCHED_DEADLINE`) is blocked by `RestrictRealtime=yes` (`isg-compute@.service:48`), negative nice / priority boost is blocked by empty `CapabilityBoundingSet=` (`CAP_SYS_NICE == 0`, `L27-28`), and cross-process scheduling is blocked by targeting strictly `self`.

---

#### 1.2.6 Item 1B.5: `SystemCallFilter=~@debug` and `kcmp` Allowlist *(Track G: Baseline-Gated)*

- **Current state**: `isg-compute@.service:53-55` sets:
  ```ini
  SystemCallFilter=@system-service
  SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug
  SystemCallErrorNumber=ENOSYS
  ```
  `kcmp` belongs to `@debug` across systemd 239/252/257. Mesa `libdrm` / RADV (`os_same_file_description()`) invokes `kcmp(getpid(), getpid(), KCMP_FILE, fd1, fd2)` to deduplicate DRM file descriptors and avoid GEM BO handle aliasing. While `SystemCallErrorNumber=ENOSYS` avoids `SIGSYS`, older EL8 Mesa / `libdrm` paths can fail or emit `os_same_file_description` errors when `kcmp` returns `ENOSYS`.
- **Minimal diff (apply ONLY if stock `v0.4.0` physical baseline receipts show `kcmp` `ENOSYS` failure or DRM fd-dedup error)**:
  ```diff
   SystemCallFilter=@system-service
   SystemCallFilter=~@mount @module @raw-io @reboot @swap @debug
  +# Mesa libdrm/RADV uses self-kcmp(KCMP_FILE) for DRM fd deduplication.
  +# Must follow ~@debug so only kcmp is re-added while ptrace/process_vm_*/perf_event_open remain denied.
  +SystemCallFilter=kcmp
   SystemCallErrorNumber=ENOSYS
  ```
- **Critical systemd 239/252/257 ordering & security proof**:
  - Because the first `SystemCallFilter=` line (`@system-service`) has no leading `~`, systemd operates in allowlist mode; `~@debug` subtracts `@debug`, and a **subsequent** `SystemCallFilter=kcmp` adds back **only** `kcmp` (placing `kcmp` *before* `~@debug` — unlike `isgd.service:45`'s `pidfd_open` which is not in `@debug` — would be silently stripped by `~@debug`!).
  - Kernel `kcmp()` runs `ptrace_may_access(task, PTRACE_MODE_READ_REALCREDS)` on both PIDs: self-comparison (`pid1 == pid2 == current`) short-circuits without needing `ptrace`, while any cross-process `kcmp` is blocked by **both** UID/dumpable checks AND SELinux denying `ptrace` for `isg_compute_t` on all other domains (`check-compute-policy.py`). All remaining `@debug` syscalls (`ptrace`, `process_vm_readv`, `process_vm_writev`, `perf_event_open`, `lookup_dcookie`) remain blocked with `ENOSYS`.

---

#### 1.2.7 Item 1B.6: Rocky 8 systemd 239 `init_t` `mounton` & `InaccessiblePaths` Regression Test *(Track U: Unconditional)*

- **Exact risk on Rocky 8 (systemd 239) / 9 (252) / 10 (257) Enforcing**:
  - `d1ff6b9` added `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus` below `TemporaryFileSystem=/run:ro` and `BindReadOnlyPaths=-/run/udev/data` (`isg-compute@.service:42-46`) and tightened `test-installed-compute.py:94-100` to `lstat()` accepting only `FileNotFoundError`.
  - This 2-file change was never executed on booted systemd 239/252/257 under SELinux Enforcing.
  - Inside `setup_namespace()`, PID 1 (`init_t`) executes namespace mounts *before* `execve()` transitions to `isg_compute_t`. Depending on systemd version mount-sorting/tmpfs handling, mounting `/run` (`tmpfs`) and masking `/run/isg*` / `/run/dbus` with `/run/systemd/inaccessible/dir` requires `allow init_t <dir_type>:dir mounton;` on `var_run_t`, `isgd_runtime_t`, `isg_compute_runtime_t`, `isg_sim_runtime_t`, `system_dbusd_var_run_t`, `udev_var_run_t`, and `tmpfs_t`. Currently `isg.te:21,98` omits explicit `mounton` (relying implicitly on EL base policy) and `check-compute-policy.py` never checks `init_t` `mounton` — creating a silent `226/NAMESPACE` regression hazard on base-policy updates.
- **Three-layer regression defense**:
  1. **Static unit regression check (`scripts/check-systemd-units.py`, unified with §3.2 & §5.5.3; run in `linux.yml`, `isg.spec:%check`, `deb/build.sh`, & `scripts/test-package.sh`)**:
     - Parses `packaging/systemd/isg-compute@.service` and `isg-compute.socket` and asserts:
       - `[Unit]` has `CollectMode=inactive-or-failed`, `BindsTo=isg-compute.socket`, `After=isg-compute.socket`.
       - `[Service]` has `TemporaryFileSystem=/run:ro`, `BindReadOnlyPaths=-/run/udev/data` (no other `/run/*` bind), `InaccessiblePaths` tokens include `{"-/run/isg", "-/run/isg-compute", "-/run/isg-sim", "-/run/dbus"}` (every entry MUST retain the `-` ignore-missing prefix so hosts without `isg-sim` never fail `226/NAMESPACE`), `PrivateNetwork=yes`, `PrivateTmp=yes`, `PrivateDevices=yes`, `DevicePolicy=closed`, `NoNewPrivileges=yes`, empty `CapabilityBoundingSet=`/`AmbientCapabilities=`, exact 64 matching `BindPaths=-/dev/dri/renderD128..191` & `DeviceAllow=/dev/dri/renderD128..191 rw` pairs (zero `/dev/nvidiactl`, `/dev/nvidia*`, `/dev/kfd`, `/dev/dri/card*`).
       - `SystemCallFilter=` starts with allowlist `@system-service`, contains `~@mount @module @raw-io @reboot @swap @debug`, and (if `kcmp` is later added post-baseline) `SystemCallFilter=kcmp` appears strictly **after** `~... @debug`.
  2. **SELinux `init_t` `mounton` policy check (`packaging/selinux/check-compute-policy.py`)**:
     - Add to `decisions()` (checked in both offline `--policy` and live Enforcing modes):
       ```python
       for target in ("var_run_t", "isgd_runtime_t", PARENT, "isg_sim_runtime_t",
                      "system_dbusd_var_run_t", "udev_var_run_t", "tmpfs_t"):
           yield MANAGER, target, "dir", "mounton", ""
       ```
     - If offline EL8/9/10 targeted policy check fails on any `isg_service_runtime` type, add `mounton` to `class dir` (`isg.te:21`) and `allow init_t isg_service_runtime:dir { ... mounton };` (`isg.te:98`) — strictly scoped to `init_t` on ISG runtime dirs (zero impact on worker/broker domains).
  3. **Live Enforcing runtime mount-namespace & audit verification (`scripts/test-installed-compute.py` + `scripts/test-package.sh`)**:
     - Before worker activation, assert host sockets `/run/isg/isgd.sock`, `/run/isg-compute/worker.sock`, `/run/dbus/system_bus_socket` (and `/run/isg-sim/device.sock` when `isg-sim.service` is active) actually exist as sockets on the host (eliminating vacuous `ENOENT` passes).
     - On the active worker PID (`worker_snapshot()`):
       - Parse `/proc/<pid>/mountinfo`: assert `/run` is mounted as filesystem type `tmpfs` with `ro` option; assert no `/run/*` child mount binds host `/run/isg`, `/run/isg-compute`, `/run/isg-sim`, or `/run/dbus` (only `/run/udev/data` `ro` or `/run/systemd/inaccessible/*` stubs permitted).
       - Assert `/proc/<pid>/ns/mnt` and `/proc/<pid>/ns/net` differ from `/proc/1/ns/{mnt,net}` (proving live mount & network namespace isolation).
       - Keep strict `(root / hidden).lstat()` accepting only `FileNotFoundError` (`ENOENT`) across all 8 hidden paths (`L94-100`).
     - In `scripts/test-package.sh`: also invoke `test-installed-compute.py` inside the Enforcing **`restart`** (and outer **`managed`**) fixed-policy runtime audit windows (`scripts/test-package.sh:613-615`, within lines 604–622) — not only outside them at line 565 — and optionally hook it inside the nested **`steady`** sub-window (`steady-begin`..`steady-end` emitted by `scripts/test-package-audit.py:508-518` within `--sample-runtime` `L497-518`, triggered by `scripts/test-installed-provider.sh:145`), so Rocky 8/9/10's strict `raw_avc == 0 && raw_user_avc == 0` runtime gate explicitly audits `init_t` namespace setup, `isg_compute_t` startup, `RefUnit`/`UnrefUnit`, and direct-`StartUnit` fail-closed.

---

### 1.3 Acceptance Gates & Mutation Verification Matrix (Section 1 Summary)

Every remediation item must pass **both** its forward acceptance gates and its concrete **break -> fail -> restore -> pass** mutation test before merging onto the post-`v0.4.0` branch:

| ID | Track | Target Files | Forward Acceptance Gate | Concrete Mutation Test (`break -> fail -> restore -> pass`) |
| --- | --- | --- | --- | --- |
| **1A** | Unconditional (Stage 2) | `packaging/selinux/isg.te`, `check-compute-policy.py`, `scripts/test-installed-compute.py` | Offline `check-compute-policy.py --policy` (EL8/9/10) + live Enforcing `check-compute-policy.py` pass; `test-installed-compute.py` passes `RefUnit` GC-pinning (`CLD_EXITED`, `status=0`, `success`) & direct-`StartUnit` fail-closed (`exit-code`); real Enforcing `isgd` physical dispatch logs `0 AVC / 0 USER_AVC`. | **M1**: Revert `isg.te:243` to `{ status stop }` -> `check-compute-policy.py` fails (`missing=['start']`). **M2**: Add `reload` or `isg_compute_unit_t:file read` -> fails (`unexpectedly allowed`). **M3**: Omit `RefUnit` in `test-installed-compute.py` -> fails (`ExecMainCode == 0`). **M4**: Drop-in `ExecStart=/bin/true` on direct-start probe -> fails (`ExecMainStatus == 0`). Restore all -> pass. |
| **1B.1** | Baseline-Gated | `packaging/selinux/isg.te`, `check-compute-policy.py` | Only applied if stock `v0.4.0` Enforcing baseline audit shows `isg_compute_t` `/tmp` (or `memfd`) AVC. Offline + live `check-compute-policy.py` pass with `type_transition` to `isg_compute_tmp_t`; `PrivateTmp` teardown logs `0 init_t AVC`. | **M1**: Replace `type_transition` with blanket `allow isg_compute_t tmp_t:file { create open read write };` -> `check-compute-policy.py` fails on missing transition & unexpected `tmp_t:file` allow. **M2**: Add `execute` to `isg_compute_tmp_t:file` -> fails (`unexpectedly allowed=['execute']`). **M3**: Drop `init_t` `unlink` on `isg_compute_tmp_t` (or `write` on `isg_compute_tmp_t:dir`) -> fails (`missing=['unlink']` / `missing=['write']`). Restore -> pass. |
| **1B.2** | Unconditional | `packaging/selinux/isg.te`, `check-compute-policy.py` | Offline + live `check-compute-policy.py` confirm `etc_t:lnk_file { getattr read }` allowed and `etc_t:file` write denied; symlinked `/etc/vulkan/icd.d/*.json` loads with `0 AVC`. | **M1**: Temporarily grant `write` on `etc_t:file` to `isg_compute_t` -> `check-compute-policy.py` fails (`unexpectedly allowed=['write']`); remove `etc_t` from `isg.te:272` against minimal base policy -> `etc_t:lnk_file` rule catches omission. Restore -> pass. |
| **1B.3** | Baseline-Gated | `packaging/selinux/isg.te`, `check-compute-policy.py` | Only applied if stock `v0.4.0` Enforcing baseline audit shows `isg_compute_t -> proc_t` AVC. Offline + live `check-compute-policy.py` pass; post-remediation real-card run reads `/proc/cpuinfo` with `0 AVC`. | **M1**: Widen `proc_t:dir` to `{ getattr open read search }` or grant `isg_compute_t isgd_t:dir search` -> `check-compute-policy.py` fails (`unexpectedly allowed`). Restore -> pass. |
| **1B.4** | Baseline-Gated | `packaging/selinux/isg.te`, `check-compute-policy.py` | Only applied if stock `v0.4.0` Enforcing baseline audit shows `self:process setsched` AVC. Offline + live `check-compute-policy.py` pass; post-remediation real-card RADV run logs `0 AVC`. | **M1**: Move `setsched` to `isg_compute_domain` (L265) or allow `isg_compute_t isgd_t:process setsched` -> `check-compute-policy.py` fails (`isg_compute_sim_t` / `isgd_t` `unexpectedly allowed=['setsched']`). **M2**: Add `self:capability sys_nice` -> fails (`unexpectedly allowed=['sys_nice']`). Restore -> pass. |
| **1B.5** | Baseline-Gated | `packaging/systemd/isg-compute@.service`, `scripts/check-systemd-units.py` | Only applied if stock `v0.4.0` physical baseline receipts show `kcmp` `ENOSYS` failure in Mesa/RADV. `systemd-analyze verify` passes on Rocky 8/9/10 & Ubuntu; static unit check passes; `ptrace` remains `ENOSYS`. | **M1**: Move `SystemCallFilter=kcmp` **before** `~... @debug` -> static checker fails (overridden allowlist). **M2**: Remove `@debug` from `~...` line -> static checker fails (`~@debug` missing). Restore -> pass. |
| **1B.6** | Unconditional | `scripts/check-systemd-units.py`, `packaging/selinux/check-compute-policy.py`, `scripts/test-installed-compute.py`, `scripts/test-package.sh` | Static check passes in hosted CI; offline + live `check-compute-policy.py` confirm `init_t` `mounton` on all 7 dir types; Rocky 8.10 (systemd 239), 9.9 (252), 10.3 (257) Enforcing & Ubuntu 24.04 pass `mountinfo` + `ns/{mnt,net}` + 8-path `ENOENT` + `0 AVC / 0 USER_AVC` in `restart`/`managed` (and nested `steady`) runtime windows. | **M1**: Strip `-/run/isg`, leading `-`, `:ro`, or `PrivateNetwork=yes` in copy of `isg-compute@.service` -> static checker fails. **M2**: Drop-in disabling `TemporaryFileSystem`/`InaccessiblePaths` in disposable VM -> `test-installed-compute.py` fails on both `mountinfo` and `unexpected private namespace entry run/isg/isgd.sock`. **M3**: Query a type lacking `init_t` `mounton` -> `check-compute-policy.py` fails (`missing=['mounton']`). Restore -> pass. |

#### Cross-Target Execution Gate Before Release Tag
1. **Offline (no VM)**: `python3 -B scripts/check-systemd-units.py`, `packaging/selinux/build.sh` on Rocky 8 native `checkmodule`, `check-compute-policy.py --policy ... --file-contexts ...` against EL8/9/10 targeted base policies, `cargo test --locked --workspace`.
2. **4-Machine Enforcing/systemd Rehearsal (`rehearse-v04.py`)**: Rocky 8.10 (systemd 239), Rocky 9.9 (systemd 252), Rocky 10.3 (systemd 257) under `Enforcing` + `auditd` (`raw_avc == 0`, `raw_user_avc == 0` in all runtime windows including compute activation; only verified RPM-matched `dbus-daemon` `policyload notice` entries in Rocky 8 outer lifecycle), plus Ubuntu 24.04 `--systemd`.
3. **Post-Remediation Physical GPU Re-Verification (after stock `v0.4.0` baseline receipts)**: Real AMD (RADV) and NVIDIA hardware dispatch through installed `isgd` (`isgd_t`) -> `isg-compute.socket` -> `isg-compute@.service` (`isg_compute_t`) on Enforcing host confirming `passed: true`, non-null bandwidth, clean `RefUnit`/`UnrefUnit` exit, and `0 AVC / 0 USER_AVC`.

---

## 2. NVIDIA `RealGpu` 未知步长（`step_* = None`）与量化写回退拒绝缺陷修复设计

> **严重级别**：Critical（物理 NVIDIA GPU 写路径缺陷，执行阶段严格遵守原版 `v0.4.0` 实卡基线优先纪律：先在原生 `v0.4.0` 采集实卡基线回执、再实施代码修复）。  
> **涉及模块**：`crates/isg-nvml-hal/src/{real.rs,transaction.rs,lib.rs}`、`crates/isg-protocol/src/{device.rs,engine.rs}`、`crates/isgd/src/trials.rs`、`crates/isgctl/src/accept.rs`、`crates/isg-nvml-hal/tests/{fixtures/public_nvml.c,real_abi.rs}`。

---

### 2.1 物理 NVIDIA 硬件完整故障链路（Exact Failure Trace）

#### (1) 根因一：`RealGpu::probe()` 全部步长字段为 `None`（公开 NVML 无步长查询 ABI）
公开 NVML 头文件（`535.104.05` / `570.86.16` / `620.85.02`，见 `crates/isg-nvml-hal/src/abi.rs:1-4,375-379,396-456` 与 `crates/isg-nvml-hal/src/real.rs:188`）仅提供上下界查询（`nvmlDeviceGetPowerManagementLimitConstraints` 在 `real.rs:188` 通过 `abi.rs:375-379` 的 `api.pair(...)` 调用，`nvmlDeviceGetClockOffsets`、`nvmlDeviceGetGpcClkMinMaxVfOffset`、`nvmlDeviceGetMinMaxClockOfPState` 位于 `abi.rs:396-456`），**不暴露**驱动/VBIOS 的量化步长。因此 `crates/isg-nvml-hal/src/real.rs` 的 `probe()` 将物理卡所有控制步长置为 `None`：
- `real.rs:149`：现代 P-state 偏移 `OffsetCaps { api: OffsetApi::ClockOffsets, ..., step_mhz: None }`
- `real.rs:179`：旧式全局偏移 `OffsetCaps { api: OffsetApi::LegacyVfOffset, ..., step_mhz: None }`
- `real.rs:207`：功率上限 `PowerCaps { ..., step_mw: None }`
- `real.rs:363`：锁频步长 `DeviceCaps { ..., locked_clock_step_mhz: None }`

#### (2) 根因二：`matches_readback()` 在 `step == None` 时退化为严格 `diff == 0`
`crates/isg-nvml-hal/src/transaction.rs:178-209` 定义唯一回读匹配谓词：
```rust
// transaction.rs:182-209
// PowerLimit  -> (mw.abs_diff(*got), p.step_mw)       (L183-189)
// ClockOffset -> (mhz.abs_diff(*got), o.step_mhz)     (L190-205)
// 其他字段     -> return requested == actual           (L206)
u64::from(difference) * 2 <= u64::from(quantum.unwrap_or(0)) // L208
```
当 `quantum` 为 `None` 时，`quantum.unwrap_or(0) == 0`，等价于强制 `difference == 0`。全仓所有校验点（`real.rs:651`、`transaction.rs:347`、`trials.rs:206,280,427,524,527,529`）均直接调用该函数，无任何容差回退。

**为何 v0.4.0 CI 未发现此缺陷**：
- `crates/isg-nvml-hal/tests/fixtures/public_nvml.c:58-59,73,88,95` 原样回存写入整数（`global_offset[..]=v`、`scoped[..]=o->current`、`configured=p->mw`），不做任何量化；
- `crates/isg-sim/src/device.rs:209,346,435` 显式通告 `step_mw: Some(1000)`、`step_mhz: Some(5|25)`、`locked_clock_step_mhz: Some(15|25)`，并在 `L457-489,533-541` 按同一已通告步长量化，从未覆盖「`step == None` + 驱动量化」组合。

#### (3) 根因三（致命放大缺陷）：`trials.rs:525-535` 拒绝认领量化写，导致脏值永久滞留物理 GPU
`isgd` 未调用 `transaction.rs:395-544` 的 `commit_verified()`（其通过 `plausible_change` 能正常回滚超容差写入，见 `apply-out-of-tolerance` 向量 `docs/discovery/deep/vectors/apply.json:265-295`），而是在 `crates/isgd/src/trials.rs` 自行实现持久化试用与恢复。当物理 NVIDIA 驱动对任意写入执行量化（例如 `accept.rs:437` 对非 1 W 步长板卡请求 `-1000 mW` 被量化为 `-5000 mW`，或 `accept.rs:463` 请求 `-1 MHz` / 用户请求 `-10 MHz` 被 15 MHz V/F 档位量化为 `-15 MHz`）时，故障精确按如下步骤发生：

1. **前置写入与回读失败（`trials.rs:241-254, 286-340`）**：
   - `L276-296` 两次验证当前硬件值等于 `baseline`，`L286` 持久化 `FieldProgress.attempted = true`。
   - `L323` 调用 `WriteEvidence::configured` -> `transaction.rs:311-354` `checked_write()`：
     - `gpu.write(bdf, requested)` 返回 `Ok(())`（驱动 `NVML_SUCCESS` 确认 -> `evidence.accepted = Some(true)`，`trials.rs:36`）；
     - 紧接着 `gpu.verify_identity()` + `gpu.read()` 读回量化值 `actual = Ok(quantized)`（`quantized != requested` 且 `quantized != baseline`）；
     - `real.rs:651-657` 因 `matches_readback == false` 写入 `readback_mismatch`；`transaction.rs:347` 返回 `verified = false`。
   - `L325-331` 将 `accepted = Some(true)`、`readback = Some(quantized)` 持久化到 `ConfigStore`（`isg-config/src/trials.rs:191-280`）。
   - `L333-340` 因 `!evidence.verified` 返回 `Err(ErrorKind::Readback, "configured setting differs from request")`。
   - `L249-253` 捕获错误并调用 `self.recover(&trial, "required trial step failed")`。
2. **回滚所有权误拒（`trials.rs:475-535, 636-646`）**：
   - `recover()` 加载 `progress`（`L465`），命中 `p.attempted == true` 且 `p.accepted == Some(true)`（不跳过 `L484`），`report.required += 1`（`L491`）。
   - `L510` 读回硬件 `Ok(current)`，因 `current == quantized != baseline` 未命中 `L512`，进入 `L521-535`：
     ```rust
     // crates/isgd/src/trials.rs:525-535
     } else if let Some(actual) = &p.readback {
         // A read known to have disagreed with the requested policy is not ownership evidence.
         matches_readback(cap, &step.requested, actual) && current == *actual
     }
     ```
   - 由于 `p.readback == Some(quantized)` 且 `matches_readback(cap, &step.requested, actual)` 仍为 **`false`**，`ours` 为 **`false`**。
   - `L532-534` 记录 `"current value cannot be attributed to this transaction"` 并 `continue`，**不生成任何恢复写任务**！
   - `L636-645`：`report.restored (0) != report.required (1)` -> 返回 **`ApplyOutcome::Partial`**，同时 `finish_recovery(bdf, tx, false)`（`isg-config/src/trials.rs:407-419`）保留 `card.pending = Some(tx)`（`TrialResult::RecoveryPending` / `TrialPhase::NeedsRecovery`）。
   - **双重后果**：(a) 量化后的值（如 `-15 MHz` 或 `235_000 mW`）**滞留在物理 GPU 上未被恢复**；(b) 卡状态永久卡死在 `NeedsRecovery`（重启 `reconcile()` 会反复触发同一 `!ours` 分支），阻塞后续试用，直到人工介入或 `nvidia-smi` 手动重置。
3. **`isgctl accept --hardware` 连锁失败（`crates/isgctl/src/accept.rs:154-187, 437, 463, 518-536`）**：
   - `start_trial()` 收到 `ApplyOutcome::Partial` -> Step 3（`trial_write_readback`）报 `failed("trial_recovery_incomplete")`（`L521`）；
   - `verify()` 随后轮询 `watchdog-status` 看到 `TrialPhase::NeedsRecovery` -> Step 4（`watchdog_rollback`）报 `failed("watchdog_recovery_incomplete")`（`L172-178`）。
   - 另有两个隐藏硬编码缺陷：即使 `isgd` 接受了容差内量化值，`accept.rs:527`（`step.readback.as_ref() == Some(&requested)`）和 `accept.rs:534`（用 `requested` 而非 `step.readback` 校验独立 `status` 快照）仍会误报 `trial_readback_mismatch`（而 `trials.rs:422-429` 的 `confirm()` 已正确比对 `accepted_value`）。

---

### 2.2 两阶段安全修复设计（绝不削弱外部修改保护）

#### Part 1：安全所有权归因修复（`crates/isg-nvml-hal/src/transaction.rs` + `crates/isgd/src/trials.rs`）

**核心原则**：将 `trials.rs::recover()` 与 `transaction.rs:444-495`（`plausible_change`）对齐，并叠加比 `commit_verified` 更严格的守护条件，确保**仅当明确证明硬件变更是由本事务已确认写操作产生、且此后未被任何外部实体改写时**才执行恢复。

1. **在 `crates/isg-nvml-hal/src/transaction.rs` 新增共享谓词 `plausible_quantized_change`**（从 `isg_nvml_hal` 公开导出）：
   ```rust
   /// Returns true iff an immediate post-setter readback (`actual`) is an in-range
   /// hardware state change on a quantizable scalar control that can plausibly result
   /// from an acknowledged (`accepted == Some(true)`) forward write.
   /// Explicitly excludes `Setting::Fan` (governed by `FanOwner` exact-duty state machine)
   /// and `Setting::LockedClocks` (handled by `optional` / exact readback policy).
   pub fn plausible_quantized_change(
       caps: &DeviceCaps,
       before: &Setting,
       requested: &Setting,
       actual: &Setting,
   ) -> bool {
       actual.field() == requested.field()
           && actual.field() == before.field()
           && matches!(
               actual,
               Setting::PowerLimit { .. }
                   | Setting::ClockOffset { .. }
                   | Setting::TemperatureLimit { .. }
           )
           && actual != before
           && validate_setting(caps, actual).is_ok()
   }
   ```
   > **为什么显式排除 `Setting::Fan`**：`Setting::Fan` 由独立 `FanOwner`（`crates/isg-fan-engine` + `crates/isgd/src/commands.rs:56-164`）以精确 `u8` 占空比守卫外部风扇控制权，NVML 百分比本身不量化；且即便 `trials.rs:527` 放行，后续 `L576` `record_fan_rollback` 也会因 `owner.expected_percent != actual` 返回 `Conflict`。显式排除可从结构上杜绝对外部手动风扇防线的任何触碰。

2. **修复 `crates/isgd/src/trials.rs:521-535` 的所有权判断逻辑**：
   ```rust
   Ok(current) => {
       step.readback = Some(current.clone());
       let ours = if optional {
           matches_readback(cap, &step.requested, &current)
       } else if let Some(actual) = &p.readback {
           current == *actual
               && (matches_readback(cap, &step.requested, actual)
                   || (p.accepted == Some(true)
                       && trial.boot_id == self.boot
                       && isg_nvml_hal::plausible_quantized_change(
                           cap,
                           &baseline,
                           &step.requested,
                           actual,
                       )))
       } else {
           matches_readback(cap, &step.requested, &current)
       };
       if !ours {
           step.detail =
               "current value cannot be attributed to this transaction".into();
           continue;
       }
       // Existing guards remain 100% intact:
       // L536: self.ceiling_allows(bdf, &baseline)
       // L541: guard_power_restore(self.gpu()?, bdf, &baseline, &current)
       // L571-574: second hardware re-read asserting &current == ours right before write!
       // L575: second guard_power_restore check
   ```
   同时在 `trials.rs:599-605` 恢复成功后，保留前向观测信息到 `step.detail`（参考 `transaction.rs:496-497`，不修改 `StepReport` 线缆结构、保持 v0.1–v0.4 兼容）：
   - 若前向回读 `p.readback` 与 `step.requested` 不相等，在 `step.detail` 中附加 `forward_readback={actual:?}`，便于操作员与测试定位实际量化档位。

3. **逐项安全不变量证明（External-Modification & Safety Matrix）**：

| 场景 / 攻击面 | 条件评估结果 | 行为 | 是否保护外部/安全约束 |
|---|---|---|---|
| **正常量化写**（`baseline=0`, `req=-10`, `ack=Ok`, `p.readback=-15`, `recover` 读回 `-15`, 同 `boot_id`） | `current == *actual` ✓, `p.accepted == Some(true)` ✓, `boot_id` 一致 ✓, `-15 != 0` ✓, `validate_setting` ✓ | 归因成功 -> 写回 `baseline (0)` -> 验证 `readback == 0` -> `ApplyOutcome::Restored` | 清除脏状态并解除 `NeedsRecovery` 锁死；写回 `baseline` 满足驱动读值幂等性（`quantize(baseline) == baseline`），`trials.rs:600` 严格 `== target` 无需放宽 |
| **量化写后发生外部修改（`recover` 前）**（`p.readback=-15`, 外部改为 `-30`） | `current (-30) == *actual (-15)` -> **`false`** | 拒绝回滚 -> `ApplyOutcome::Partial`，保留 `-30` | **100% 保护** |
| **量化写后发生外部修改（`recover` 两次读之间）**（`L510` 读 `-15`, `L571` 读 `-30`） | `L572` `&current != ours` -> `Err(Conflict)` | 中止回滚 -> 零恢复写，保留 `-30` | **100% 保护** |
| **不确定 ACK（`Timeout`/`Io`）+ 不匹配回读**（`p.accepted == None`, `p.readback=-15`） | `matches_readback` ✗ 且 `p.accepted == Some(true)` ✗ | 拒绝归因 -> 零恢复写 | **100% 保护**（防止误覆盖超时窗口内的外部写入） |
| **前向回读缺失或崩在 `record_step_result` 前**（`p.readback == None`） | 进入 `else` 分支，仅认 `matches_readback(cap, req, current)` | 无法归因时不覆盖（fail-closed） | **100% 保护** |
| **驱动异常返回越界值**（如 `-999 MHz`） | `validate_setting(cap, actual)` -> `Err` | 拒绝归因 | **100% 保护** |
| **量化回落到基线**（`req=-1`, 驱动四舍五入回 `0 == baseline`） | 若仍为 `0` 命中 `L512` 无需恢复写；若外部改为 `-30`，`current != actual` 且 `actual != baseline` 双重为 `false` | 不覆盖外部 `-30` | **100% 保护** |
| **跨主机重启（`trial.boot_id != self.boot`）** | `trial.boot_id == self.boot` -> **`false`** | 若卡已复位为 `baseline` 由 `L512` 结束；若为非基线值（必为新启动其他程序写入），绝不覆盖 | **100% 保护**（同 boot 内 daemon 崩溃重启 `reconcile()` 仍可正常恢复） |
| **Safeguard+ 保护上限 / 更紧 `enforced_power_limit`** | 仍经 `L536`/`L569` `ceiling_allows` 与 `L541`/`L575` `guard_power_restore` | 拒绝抬高功率上限 | **100% 保护** |
| **外部手动风扇** | `Setting::Fan` 被 `plausible_quantized_change` 显式排除 | 仅由 `FanOwner` 控制 | **100% 保护** |

---

#### Part 2：量化容差策略、单一事实来源与 `accept --hardware` 步长探测设计（严禁猜测硬件常量）

##### (1) 架构约束与依赖边界
- `RealGpu::probe()`（`real.rs:116-367`）是纯只读枚举路径，**严禁**发试探写，也**严禁**硬编码猜测 `step_mw = Some(1000)` 或 `step_mhz = Some(15)`（不同板卡 VBIOS 功率步长可为 1 W / 5 W / 250 mW / 百分比 TDP；不同 GPU 架构与域的时钟步长可为 1 / 5 / 7.5 / 15 / 25 MHz）。因此 `RealGpu` 初始探测继续忠实报告 `step_*: None`。
- `crates/isgctl/Cargo.toml` 不依赖 `isg-nvml-hal`（仅依赖 `isg-protocol`，保持 CLI 无 NVML 动态加载依赖）。为消除 `isg-nvml-hal`、`isgd`、`isgctl` 三端回读规则漂移，将纯数据谓词 `matches_readback` 下沉至 `crates/isg-protocol/src/device.rs`（`DeviceCaps::matches_readback(&self, requested: &Setting, actual: &Setting) -> bool`），`crates/isg-nvml-hal/src/transaction.rs::matches_readback` 直接委托调用之（零新增外部 crate 依赖）。

##### (2) 原版 `v0.4.0` 实卡基线证据门控与两档策略决策树
按照原版实卡基线优先纪律，先在 stock `v0.4.0`（Phase N3，带 `nvidia-smi` 基线保护）实测并归档真实物理 NVIDIA 卡（`535`/`570`/`620+`）的观测元组：
`(gpu_model, driver_version, field, baseline, requested, driver_ack, readback, delta)`。

- **常规 `isgd apply` / `confirm` 的默认回读校验策略（推荐维持严格 `diff == 0` 当 `step == None`）**：
  - 当未知步长（`step == None`）时，通用超频/调功接口**不应**静默放宽容差接受高于请求的偏移或功率（例如请求 `+10 MHz` 却静默接受 `+15 MHz`，或请求 `239 W` 却接受 `245 W`，违背安全契约）。
  - 配合 **Part 1** 修复：若驱动量化导致不匹配，`isgd` 安全回滚至 `baseline`（`ApplyOutcome::Restored`）并在 `StepReport.detail` 记录 `forward_readback`，调用方或用户据此改用真实网格对齐值重新下发，即可达成 `diff == 0` 精确验证与 `WriteSupport::Verified`。
- **条件分支（仅当原版 `v0.4.0` 实卡基线回执证明存在非标准/分数步长 SKU 时启用）**：
  - **分支 2-i（预期常见情况）**：所有实测 NVIDIA 卡对标准向下倍数（功率 `-1000` / `-5000` / `-10000 mW`，图形偏移 `-15` / `-30 MHz`）均能精确读回 `diff == 0` -> 保持 `matches_readback` 在 `step == None` 时严格 `diff == 0`，不做任何容差放宽，不改 `StepReport` 字段。
  - **分支 2-ii（若原版 `v0.4.0` 实卡基线发现分数瓦特/非标准 VBIOS 步长，如 1% TDP = `3200 mW` 或 `7.5/13 MHz` PLL 导致标准倍数仍无法 `diff == 0`）**：
    - 采用**类型化网格对齐二次试探（Typed Grid-Snap Probing）**，而非静默放宽 `matches_readback`：
      1. 在 `crates/isg-protocol/src/engine.rs:169` 的 `StepReport` 增加向后兼容可选字段（`StepReport` 无 `deny_unknown_fields`，v0.1–v0.4 客户端自动忽略）：
         ```rust
         #[serde(default, skip_serializing_if = "Option::is_none")]
         pub forward_readback: Option<Setting>,
         ```
         仅当回滚发生且前向观测与恢复后 `readback` 不同时填充，其余场景序列化字节 100% 不变。
      2. 当 `accept --hardware` 收到 `ApplyOutcome::Restored` 且 `step.forward_readback == Some(snapped)` 满足**严格向下安全条件**（`PowerLimit`: `min_mw <= snapped < baseline`；`ClockOffset`: `min_mhz <= snapped < baseline`）时，`accept` 用**新事务 ID** 显式请求 `snapped`（驱动自己证明合法的网格点）-> 达成精确 `diff == 0`、`WriteSupport::Verified` 且全程零放宽容差！
    - **明确否决的反模式**：(a) 在 `RealGpu::probe()` 硬编码猜测 `step_mw`/`step_mhz`；(b) 在 `matches_readback` 无条件允许向上超调（`actual > requested`）。

##### (3) `crates/isgctl/src/accept.rs` 精准改造（Part 2 必做项）
1. **修复 `target()` 对 `caps.capabilities["power.write"]` 的 `"verified: ..."` 前缀判定（`accept.rs:431`）**：
   - 当前 `accept.rs:431` 仅精确匹配 `matches!(s.as_str(), "untested" | "verified" | "available")`，而 `RealGpu::read()`（`crates/isg-nvml-hal/src/real.rs:653`）在首次验证写成功后会写入 `"verified: {current:?}"`（不匹配时写入 `"readback_mismatch: ..."`），并在 `RealGpu::devices()`（`real.rs:590-595`）将其写入 `caps.capabilities["power.write"]`。这会导致同一 `isgd` 进程上后续再次执行 `isgctl accept --hardware` 时静默跳过 `PowerLimit`。
   - 将 `accept.rs:431` 改为接受 `s == "untested" || s == "verified" || s == "available" || s.starts_with("verified:")`（或与 `crates/isg-nvml-hal/src/transaction.rs:66` 对齐，排除 `"symbol_missing" | "read_only"`），确保同进程多次 `accept --hardware` 均稳定选中 `PowerLimit`。
2. **消除 `start_trial()` 的 `== requested` 硬编码（`accept.rs:525-536`）**：
   - 验证 `step.attempted && !step.restored && step.before.as_ref() == Some(&before) && step.requested == requested`；
   - 取出 `let Some(observed) = step.readback.as_ref() else { return Err(failed("trial_readback_mismatch")); };`；
   - 强制 **`observed != &before`**（杜绝 `-1 MHz` 舍入回 `0 MHz` 假通过）且 **`cap.matches_readback(&requested, observed)`**（`step == None` 时仍等价 `observed == &requested`；`step == Some(q)` 时与 `isgd` 完全一致）；
   - 独立 `snapshot()`（`accept.rs:531-536`）将 `expected.insert(requested.field(), observed.clone())` 与 `fresh.settings` 比对（对齐 `trials.rs:422-429`）；
   - `rollback()`（`accept.rs:658`）保持严格 `fresh.settings == base.snapshot.settings` 不变。
3. **用有界、纯向下候选步长梯队替换 `-1 MHz` 单发猜测（`accept.rs:424-484`），并打通 `verify()` 事务 ID 传递（`accept.rs:146-196`）**：
   - 当 `power.step_mw == Some(s)` / `offset.step_mhz == Some(s)` 时，保持单一候选 `baseline - s`（现有 `sim` 行为 100% 不变）。
   - 当 `step == None`（物理 `RealGpu`）时，构建严格有界、仅向下调节的候选列表（全部要求 `candidate >= min` 且 `candidate < baseline`，绝不抬高功率或频率）：
     - **PowerLimit 梯队**：`[1_000, 5_000, 10_000] mW`（分别覆盖 1 mW/100 mW/250 mW/500 mW/1 W、5 W、2.5 W/10 W 常见板卡步长，单步上限受 `min_mw` 约束）；
     - **Graphics ClockOffset 梯队**：`[15, 30] MHz`（`15 MHz` 同时是 `1 / 3 / 5 / 15 MHz` 的公倍数，对 1 MHz 无量化驱动与 5/15 MHz 量化驱动均可首轮 `diff == 0` 命中；仅当 `baseline - min_mhz < 15` 时才回退 `1 MHz`）。
   - **严格中止不变量与 `verify()` 事务 ID 贯通（`accept.rs:146-196`, Fail-Closed Ladder Gate）**：
     - 将 `transaction_id()` 生成下沉到 `start_trial()` 的梯队循环内，每次候选生成独立唯一 `transaction_id`，并修改 `verify()`（`accept.rs:146-196`）与 `start_trial()` 签名，使 `start_trial()` 同时在成功路径（返回 `Ok(TrialObservation { transaction, deadline })`）和失败路径（返回 `(Option<String>, Issue)` 携带最后一次实际尝试的 `transaction_id`）向 `verify()` 回传**当前激活或最后一次尝试的 `transaction_id`**；`verify()` 随后用该精确 `transaction_id` 执行失败后 `watchdog()` 巡检（`accept.rs:165-186`）与 `TrialObservation` -> `rollback()`（`accept.rs:188-196`），消除原 `L146` 单次预生成 ID 与多候选梯队脱节的缺口；
     - **仅当**上一候选返回 `ApplyOutcome::Restored`（Part 1 已把硬件完整恢复回 `baseline`）且重新调用 `snapshot()` 确认 `fresh.pending.is_none() && fresh.settings == base.snapshot.settings` 时，才允许尝试梯队下一候选（总尝试次数上限 ≤ 3 次功率 + 2 次时钟，且优先只测首类可用字段）；
     - 若任一次返回 `ApplyOutcome::Partial`、`ApplyOutcome::Unknown`、权限拒绝、设备丢失或基线漂移，**立即终止并报错**，同时向 `verify()` 回传该次 `transaction_id` 供 `watchdog()` 确认恢复状态，绝不继续探测！
   - 公开 `AcceptanceReport` 仍仅输出固定 `&'static str` 原因码（遵守 `accept.rs:31` 脱敏契约）；量化探测明细仅在 `isgd` 日志及本地现场回执中记录。

---

### 2.3 单元测试、集成测试与变异验证规范（Unit + Integration + Mutation Tests）

#### (1) `crates/isg-nvml-hal/tests/fixtures/public_nvml.c` 量化驱动模拟模式
在不破坏现有默认行为（环境变量未设置时 100% 等价原夹具）的前提下，新增 5 个环境变量控制：
- `ISG_FIXTURE_POWER_STEP_MW`（如 `"1000"` / `"5000"`）：在 `nvmlDeviceSetPowerManagementLimit_v2`（`L88`）和 `nvmlDeviceSetPowerManagementLimit`（`L95`）中对写入值按步长量化并钳位至 `[100000, 300000]`；
- `ISG_FIXTURE_CLOCK_STEP_MHZ`（如 `"15"`）：在 `nvmlDeviceSetGpcClkVfOffset`（`L58`）、`nvmlDeviceSetMemClkVfOffset`（`L59`）和 `nvmlDeviceSetClockOffsets`（`L73`）中对写入值按步长量化并钳位至 `[-200, 200]`；
- `ISG_FIXTURE_QUANTIZE_MODE`：`"nearest"`（默认，同 `isg-sim` `nearest()`）或 `"floor"`（向 $-\infty$ 向下取整，精确复现 `-1 MHz -> -15 MHz` 与 `239_000 mW -> 235_000 mW`）；
- `ISG_FIXTURE_EXTERNAL_POWER_MW` / `ISG_FIXTURE_EXTERNAL_CLOCK_MHZ`：在对应 getter（`L56,57,66,94`）读取时模拟外部控制器篡改硬件值（确定性、零线程竞态）。

`crates/isg-nvml-hal/tests/real_abi.rs`：
- 在现有 `public_nvml_abi`（`L466-470`）中追加 `.env_remove(...)` 清除上述 5 个环境变量，保证现有四分支测试零串扰；
- 新增独立子进程测试 **`public_nvml_quantized_write_and_rollback`**（覆盖 `branch = 535` 旧接口与 `branch = 570 / 620` 现代接口）：
  1. 确认 `RealGpu::devices()` 报告 `step_mw: None`、`step_mhz: None`、`locked_clock_step_mhz: None`；
  2. 在 `ISG_FIXTURE_CLOCK_STEP_MHZ=15` + `ISG_FIXTURE_POWER_STEP_MW=1000` + `floor` 下，分别写入非对齐值（`-1 MHz -> -15 MHz`、`239_500 mW -> 239_000 mW`）：断言 `RealGpu::read` 返回量化值并记录 `readback_mismatch`（不为 `WriteSupport::Verified`），且 `apply_transaction()` 返回 `ApplyOutcome::Restored`、硬件恢复至精确基线（`0 MHz` / `240_000 mW`）；
  3. 写入对齐值（`-15 MHz`、`239_000 mW`）：断言 `apply_transaction()` 返回 `ApplyOutcome::Applied` 且 `WriteSupport::Verified`；
  4. 注入 `ISG_FIXTURE_EXTERNAL_*` 后断言回滚中止并返回 `ApplyOutcome::Partial`、外部值保持不变。

#### (2) `crates/isgd/src/trials.rs` 单元测试（`#[cfg(test)] mod tests`）
在 `crates/isgd/src/service.rs` 增加仅 `#[cfg(test)]` 可见的 `Service::with_test_backend(opts, store, backend: Box<dyn GpuBackend>)` 构造辅助，构建模拟 `RealGpu` 能力特征（`step_mw: None`, `step_mhz: None`, `locked_clock_step_mhz: None`）且可脚本化量化/外部写入/超时/重启的 `QuantizingMockGpu`（外加一条加载真实量化 `libnvidia-ml.so.1` 的 `isgd` 子进程集成测试）：

| 测试编号与名称 | 输入与注入故障 | 修复前表现（验证复现） | 修复后断言 |
|---|---|---|---|
| **T1** `quantized_write_rolls_back_to_baseline_when_step_none` | (a) 功率 `240_000 -> req 239_500 -> quant 239_000`（1000 mW）；(b) 偏移 `0 -> req -1 (floor -> -15)` 及 `req -10 (nearest -> -15)`（15 MHz）；(c) 多步事务 `[Power 精确, Clock 量化]` | `ApplyOutcome::Partial`，GPU 滞留 `-15 MHz`/`239_000 mW`，`store.trials()` 永久卡死 `NeedsRecovery` | `ApplyOutcome::Restored`，`restored == required`，逆序恢复全部基线，硬件回归 `0 MHz`/`240_000 mW`，`store.trials()` 清空，`detail` 保留 `forward_readback` |
| **T2** `quantized_noop_to_baseline_and_subsequent_external_write` | (a) `0 -> req -1 -> nearest 0`；(b) 同上但在 `recover()` 前外部改为 `-30 MHz` | (a) `Restored`；(b) `Partial` | (a) `ApplyOutcome::Restored` 且零多余恢复写；(b) `ApplyOutcome::Partial` 且保留外部 `-30 MHz` |
| **T3** `external_modification_after_quantized_write_aborts_rollback` | (a) `apply_step` 写入 `-10 -> quant -15` 后、进入 `recover()` 前外部改为 `-30`；(b) `recover()` `L510` 读 `-15` 与 `L571` 复读之间外部改为 `-30` | `Partial` | 两种时机均返回 `ApplyOutcome::Partial`，零恢复写，硬件保留 `-30 MHz` |
| **T4** `uncertain_ack_with_unmatched_readback_refuses_ownership` | 前向写返回 `Err(Timeout)`（`p.accepted == None`），回读 `-15 MHz`（不匹配 `-10 MHz`） | `Partial` | 拒绝归因（`ApplyOutcome::Partial`，零恢复写），证明 `p.accepted == Some(true)` 生效 |
| **T5** `out_of_bounds_quantized_readback_refuses_ownership` | 前向写 `Ok(())`，异常回读 `-999 MHz`（超出 `[-200, 200]`） | `Partial` | `validate_setting` 拒绝，`ApplyOutcome::Partial`，零恢复写 |
| **T6** `cross_boot_quantized_readback_refuses_ownership` | 持久化 `trial.boot_id != service.boot`，`p.accepted = Some(true)`，`p.readback = Some(-15)`，硬件当前 `-15` | `Partial` | 跨重启拒绝量化归因（`ApplyOutcome::Partial`，零恢复写） |
| **T7** `power_ceiling_and_enforced_limit_block_quantized_restore` | 功率量化 `240_000 -> 235_000`，同时存在更紧 `enforced_power_limit = 220_000` 或 `protection_ceiling = 230_000` | `Partial` | 归因后仍被 `ceiling_allows` / `guard_power_restore` 拦截，保留 `235_000 mW` |
| **T8** `fan_mismatch_excluded_from_quantized_attribution` | `Fan { index: 0, percent: Some(60) }` 回读 `Some(58)` | `Partial` | `plausible_quantized_change` 返回 `false`，外部风扇防线零削弱 |
| **T9** `reconcile_after_restart_recovers_quantized_write_same_boot` | 同 `boot_id` 持久化 `p.accepted = Some(true), p.readback = Some(-15)`，重建 `Service` 调 `reconcile()` | 返回 `Ok(false)` 永久卡死 | `reconcile()` 返回 `Ok(true)`，硬件恢复 `0 MHz`，`pending` 清空 |

#### (3) `crates/isgctl/src/accept/tests.rs` 单元测试
- **A1** `hardware_step_none_uses_bounded_downward_ladder`：
  - 模拟 5 W 功率步长卡（`step_mw: None`, `baseline=240_000`）：候选 1（`-1000 mW`）返回 `ApplyOutcome::Restored` -> 候选 2（`-5000 mW`）返回 `ApplyOutcome::Applied` -> 看门狗到期回归 `240_000 mW` -> 通过；
  - 模拟仅图形偏移的 15 MHz 步长卡（`power: None`, `step_mhz: None`）：首轮请求 `-15 MHz`（非 `-1 MHz`）一次命中通过。
- **A2** `hardware_ladder_aborts_immediately_on_partial_or_unknown`：候选 1 返回 `ApplyOutcome::Partial` 或 `Unknown` 时立即中止，断言总 `apply` 调用次数 `== 1`。
- **A3** `start_trial_verifies_independent_snapshot_against_observed_readback`：当 `step_mw: Some(5000)` 允许合法量化回读 `observed != requested` 且 `observed != before` 时，`start_trial` 校验 `fresh.settings == observed` 通过；若 `observed == before` 或 `fresh.settings != observed` 仍报 `trial_readback_mismatch`。
- **A4** `target_accepts_verified_detail_prefix_and_verify_tracks_active_ladder_tx`：当 `caps.capabilities["power.write"]` 为 `RealGpu::read()` 写回的 `"verified: PowerLimit { mw: 239000 }"` 时，`target()` 仍稳定选择 `PowerLimit`（而非静默跳过）；且梯队第 2 个候选触发回读/恢复失败时，`verify()` 传递给 `watchdog()` 与 `rollback()` 的 `transaction_id` 精确等于第 2 个候选的 ID（而非第 1 个候选或预生成 ID）。

#### (4) 强制变异验证清单（Mutation Verification：Break -> Fail -> Restore -> Pass）
每项修复落地后必须逐条执行变异验证并归档结果：
1. **M1（还原 Bug）**：临时移除 `trials.rs:527` 的 `plausible_quantized_change` 分支 -> 确认 **T1、T9** 均因 `ApplyOutcome::Partial` 与脏 GPU 状态 **FAIL**；恢复后 **PASS**。
2. **M2（破坏外部修改检查）**：临时移除 `current == *actual` -> 确认 **T3a** 因误覆写 `-30 MHz` **FAIL**；恢复后 **PASS**。
3. **M3（破坏 ACK 证明要求）**：临时移除 `p.accepted == Some(true)` -> 确认 **T4** **FAIL**；恢复后 **PASS**。
4. **M4（破坏越界校验）**：临时移除 `validate_setting(cap, actual).is_ok()` -> 确认 **T5** **FAIL**；恢复后 **PASS**。
5. **M5（破坏跨启动隔离）**：临时移除 `trial.boot_id == self.boot` -> 确认 **T6** **FAIL**；恢复后 **PASS**。
6. **M6（还原 `-1 MHz` 猜测）**：临时将 `accept.rs:463` 改回 `unwrap_or(1)` -> 确认 **A1**（15 MHz 偏移卡）首轮 **FAIL**；恢复后 **PASS**。
7. **M7（CI 门禁）**：在 `public_nvml_quantized_write_and_rollback` 中临时注释 `public_nvml.c` 的量化逻辑 -> 确认测试断言 `readback != requested` 失败（证明夹具确实在执行量化，非空过）；恢复后 **PASS**。

---

## 3. NVIDIA Proprietary Vulkan ICD Boundary, Worker Resource Quotas, and `render`/`video` Group Compatibility

> **Design Scope & Stock `v0.4.0` Baseline Gate**: This section specifies post-`v0.4.0` (`d1ff6b9`) engineering remediations without altering code or packages prior to stock `v0.4.0` physical-GPU baseline receipt capture. All proposals preserve the `v0.4.0` compute invariants ([v0.4 GPU Compute Spec](V04-GPU-COMPUTE-SPEC.md), [Compute Worker](V04-COMPUTE-WORKER.md): `expected_min_work > 0`, strict `passed`, `_gib_s` = $2^{30}$ vs `_gb_s` = $10^9$, no GPU 0 fallback, CLI disconnect $\neq$ cancel) and `docs/V04-PACKAGING.md:15` (installation never modifies host GPU device ownership or permissions).

---

### 3.1 NVIDIA Proprietary Vulkan ICD Access Boundary

#### 3.1.1 Exact Confinement Barriers in `v0.4.0` (`d1ff6b9`)

`isg-compute@.service` and `isg.te` confine hardware compute workers to standard DRM render nodes (`renderD128..191`). Unlike Mesa **RADV** (AMD) and Mesa **NVK** (open-source NVIDIA Vulkan), the proprietary NVIDIA Vulkan ICD (`libGLX_nvidia.so.0` / `libnvidia-glcore.so` via `nvidia_icd.json`) cannot initialize through `/dev/dri/renderD*` alone; it opens NVIDIA Resource Manager (`nvidia.ko`, char major `195`) and optionally `nvidia-uvm` character nodes, reads `/proc/driver/nvidia/*`, and may allocate executable memory mappings. Six distinct barriers interact in `v0.4.0`:

| # | Barrier & Exact Source | Current `v0.4.0` Enforcement | Exact Failure Mode for Proprietary NVIDIA Vulkan ICD |
|---|---|---|---|
| 1 | **Private `/dev` + Render-Only Binds**<br>`packaging/systemd/isg-compute@.service:59-123`<br>`scripts/test-installed-compute.py:86-100` | `PrivateDevices=yes`; `BindPaths=-/dev/dri/renderD128` .. `-/dev/dri/renderD191`. `test-installed-compute.py:94-100` actively asserts `dev/nvidiactl` raises `FileNotFoundError` inside worker `/proc/<pid>/root`. | `open("/dev/nvidiactl")` returns `ENOENT`; `/dev/nvidia<N>` and `/dev/nvidia-uvm` do not exist in the worker mount namespace. |
| 2 | **Device Cgroup Allowlist**<br>`packaging/systemd/isg-compute@.service:126-190` | `DevicePolicy=closed` + literal `DeviceAllow=/dev/dri/renderD128 rw` .. `renderD191 rw` (literal paths required by EL8 systemd 239; compare `isgd.service:28` `DeviceAllow=char-nvidia-frontend rw`). | Even if mounted, cgroup v1 `devices` / cgroup v2 eBPF device filter returns `EPERM` for major `195` (`nvidia-frontend`) and dynamic `nvidia-uvm` major. |
| 3 | **W^X / MDWE + SELinux `execmem`**<br>`packaging/systemd/isg-compute@.service:51`<br>`packaging/selinux/isg.te:264-277` | `MemoryDenyWriteExecute=yes` (seccomp `EPERM` on `PROT_WRITE\|PROT_EXEC` and Linux 6.3+ `PR_SET_MDWE` refusing `W->X` `mprotect`). Independently, SELinux `isg_compute_t` has **no** `self:process execmem`. | Proprietary `libnvidia-glcore.so` dispatch thunks or shader JIT paths attempting `RWX` `mmap` or `W->X` `mprotect` fail with `EPERM`/`EACCES` (yielding `VK_ERROR_INITIALIZATION_FAILED` / `VK_ERROR_OUT_OF_HOST_MEMORY` or fatal `SIGSEGV`/`SIGABRT`). *(Note: `SystemCallErrorNumber=ENOSYS` at `:55` does not override MDWE `EPERM`, and relaxing MDWE alone still hits SELinux `execmem` under Enforcing.)* |
| 4 | **SELinux `isg_compute_t` Device & `/proc` Rules**<br>`packaging/selinux/isg.te:269-277`<br>`packaging/selinux/check-compute-policy.py:80,95-97,210-211` | Only `dri_device_t:chr_file { getattr ioctl map open read write }` with `allowxperm ioctl { 0x6400-0x64ff }`. `check-compute-policy.py:95-97` asserts **denial** of `xserver_misc_device_t` (EL label for `/dev/nvidia*` & `/dev/nvidiactl`, cf. `isgd_t` at `isg.te:214-215`). Also omits `proc_t` read (`/proc/driver/nvidia/*`), `etc_t:lnk_file` read (ICD JSON symlinks), and `tmp_t`/`tmpfs_t:file` write. | Under EL8/9/10 Enforcing, any access to `/dev/nvidia*` triggers `xserver_misc_device_t` AVC; `/proc/driver/nvidia/params` triggers `proc_t` AVC; symlinked `/etc/vulkan/icd.d/nvidia_icd.json` triggers `etc_t:lnk_file` AVC. |
| 5 | **Missing `__GL_SHADER_DISK_CACHE=0`**<br>`packaging/systemd/isg-compute@.service:30-31` | `PrivateTmp=yes` + `Environment=XDG_CACHE_HOME=/tmp MESA_SHADER_CACHE_DISABLE=true` disables only Mesa's cache, not NVIDIA's shader cache (`__GL_SHADER_DISK_CACHE=0`). | Even when `nvidia_icd.json` is merely probed during `vkCreateInstance`, NVIDIA's ICD may attempt to create `/tmp/nvidia/GLCache`, triggering `tmp_t` AVCs under Enforcing ([v0.4 Packaging](V04-PACKAGING.md) and [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md) require 0 AVCs) or wasting private tmpfs RAM in a single-job worker that discards `/tmp` on exit. |
| 6 | **`VK_ERROR_INITIALIZATION_FAILED` Misclassification**<br>`crates/isg-compute-worker/src/fence.rs:8-22`<br>`crates/isg-compute-worker/src/device.rs:180,184,231-232` | `classify_vk()` maps `ERROR_INCOMPATIBLE_DRIVER` to `Unsupported`, but **`ERROR_INITIALIZATION_FAILED` falls through to `_ => TerminationReason::WorkerExit`** (`fence.rs:20`). | Violates `docs/V04-PACKAGING.md:15` ("对没有可用渲染节点或需要其他控制节点的驱动，硬件工作负载应报告不可用"). Worse, on a pure-NVIDIA host where `vkEnumeratePhysicalDevices` (`device.rs:184`) returns `ERROR_INITIALIZATION_FAILED`, the worker emits `WorkerExit`; yet if Mesa `lavapipe` happens to be co-installed, `enumerate_physical_devices` returns `Ok([CPU])` and `selected.ok_or(Unsupported)` (`device.rs:199`) emits `Unsupported` — making the error code accidentally depend on unrelated packages! |

#### 3.1.2 Architectural Comparison: Option A vs Option B vs Option C

> **Key observation**: **Option C is orthogonal to Options A and B** and should be implemented unconditionally after stock `v0.4.0` baseline capture. The architectural trade-off is between **Option A** (render-only core forever) and **Option A + Opt-In Option B** (render-only core default + administrator opt-in proprietary NVIDIA compute overlay).

| Dimension | Option A: Strict Render-Node-Only Core (Default) | Option B: Opt-In NVIDIA Compute Drop-In + Separate SELinux Sub-Module (`isg_nvidia_compute.pp`) | Option C: Clean `Unsupported` vs `WorkerExit` Separation (`device.rs`/`fence.rs`) |
|---|---|---|---|
| **Supported Hardware ICDs** | Mesa **RADV** (AMD), Mesa **NVK** (open-source NVIDIA). Proprietary NVIDIA Vulkan ICD explicitly unsupported under default confinement. | Adds opt-in proprietary NVIDIA Vulkan ICD (`libGLX_nvidia.so.0`) on explicitly enrolled hosts; zero change on non-NVIDIA / default hosts. | Applies to all hosts (AMD, NVIDIA, headless, `video`-group mismatch, MDWE failure). |
| **Core `isg-compute@.service` & `isg_compute_t` Changes** | **None** to device/MDWE/SELinux boundaries; add only `__GL_SHADER_DISK_CACHE=0` (`L31`). | Core unit and `isg_compute_t` stay **100% untouched**; opt-in drop-in selects separate domain `isg_compute_nv_t` from standalone `isg_nvidia_compute.pp` (priority 210). | Rust code only (`device.rs`, `fence.rs`); zero sandbox weakening. |
| **Attack Surface Delta** | **Zero** expansion. `isg_compute_t` never touches `xserver_misc_device_t` or `execmem`. | Confined strictly to opted-in NVIDIA hosts. Exposes **unprivileged** NVIDIA RM ioctl surface (`0x4600-0x46ff`) + optional UVM ioctls + (only if physical baseline receipts require B2) `execmem`/MDWE relaxation **solely** to `isg_compute_nv_t`. | **Zero** expansion (`read_dir("/dev")` uses already-granted `device_t:dir read`; zero `stat` on `xserver_misc_device_t`). |
| **NVML Admin Control-Path Isolation** | Absolute (no `/dev/nvidia*` visible). | **Kernel capability enforced, not ioctl-filtered** (see detailed audit below). | N/A (diagnostic accuracy only). |
| **EL8/9/10 Enforcing Matrix Risk** | **Lowest** (all `check-compute-policy.py` & `test-installed-compute.py` assertions unchanged). | **Low on default hosts** (`isg_nvidia_compute.pp` not loaded by `%post`); dedicated opt-in policy & runtime checks verify opted-in hosts. | **Zero** (pure userspace error mapping + stderr diagnostics). |
| **Product Coverage Gap** | Production RTX 40/50 workstations running proprietary NVIDIA drivers (required by NVML) cannot run `stress start` (`vulkan_hardware`). | Closes RTX 40/50 proprietary-driver Vulkan stress gap cleanly via explicit admin opt-in. | Eliminates false `worker_exit` on confined/unsupported hosts and makes MDWE vs missing-node failures distinguishable. |

##### Deep Dive — Option A (Strict Render-Node-Only Core Baseline)
1. **Unit & SELinux posture**: Keep `packaging/systemd/isg-compute@.service:59-190` strictly `PrivateDevices=yes`, `DevicePolicy=closed`, `renderD128..191` only, `MemoryDenyWriteExecute=yes`, and keep `isg_compute_t` strictly `dri_device_t` (`allowxperm 0x6400-0x64ff`).
2. **Unconditional hygiene fix**: Update `packaging/systemd/isg-compute@.service:31` to:
   ```ini
   Environment=XDG_CACHE_HOME=/tmp MESA_SHADER_CACHE_DISABLE=true __GL_SHADER_DISK_CACHE=0
   ```
   Mesa/RADV ignores `__GL_*`; on NVIDIA hosts where `nvidia_icd.json` is present during loader enumeration, this prevents `/tmp` cache-write AVC noise.
3. **Explicit documentation alignment**: State unambiguously in `docs/V04-PACKAGING.md`, `docs/V04-NVIDIA.md`, `docs/V04-COMPUTE-WORKER.md`, and `docs/HARDWARE-ACCEPTANCE.md` that default `isg-compute@.service` supports DRM render-node ICDs (Mesa RADV / NVK), while proprietary NVIDIA Vulkan ICD is unsupported under default render-only confinement (reporting `unsupported` cleanly via Option C) and NVML monitoring/trials/safeguard via `isgd` are unaffected.

##### Deep Dive — Option B (Opt-In, Explicitly Audited NVIDIA Compute Overlay — Gated on Stock `v0.4.0` Baseline Receipts)

If product scope after stock `v0.4.0` baseline capture requires `vulkan_hardware` stress on hosts running NVIDIA's proprietary driver (where Mesa NVK cannot coexist with `nvidia.ko`/NVML), Option B MUST obey four hard architectural rules:

1. **Separate Opt-In SELinux Sub-Module (`isg_nvidia_compute.pp`, Priority 210) + Dedicated Domain (`isg_compute_nv_t`) — NOT an SELinux Boolean on `isg_compute_t`**:
   - **Why NOT an SELinux boolean**: In SELinux policy language (`checkmodule -M -m` on EL8), **`allowxperm` cannot appear inside conditional `if (bool) { ... }` blocks**. Using a boolean would either force unconditional `allowxperm` rules onto `isg_compute_t` (polluting `check-compute-policy.py` and SELinux audits on AMD/non-NVIDIA hosts) or require dropping ioctl xperm filtering altogether.
   - **Clean architecture (following `packaging/selinux/v02-nss.inc` + `packaging/selinux/v02-nss.sh`, compiled by `packaging/selinux/build.sh` into `isg_v02_nss.pp` and installed at `/usr/share/selinux/packages/isg_v02_nss.pp`)**:
     - In base `isg.te`, introduce attribute `isg_compute_hw_domain` attached to `isg_compute_t`, replacing direct `isg_compute_t` on both the `isgd_t` supervision rules (`isg.te:236-238,244-245,252`) **and** the shared Vulkan-loader / DRM render-node baseline (`isg.te:269-277`: `root_t`/`var_run_t`/`tmpfs_t`/`device_t`/`etc_t`/`usr_t`/`lib_t`/`sysfs_t`/`udev_var_run_t` + `dri_device_t` `allowxperm 0x6400-0x64ff`; alternatively, if keeping `isg.te:269-277` pinned directly to `isg_compute_t`, explicitly declare those identical rules for `isg_compute_nv_t` in `isg_nvidia_compute.te`). Base `isg_compute_t` (and `isg_compute_hw_domain`) retains **zero** `xserver_misc_device_t`, **zero** `proc_t`, and **zero** `execmem`.
     - Ship an **opt-in** compiled sub-module `/usr/share/selinux/packages/isg_nvidia_compute.pp` + SHA-pinned installer helper `/usr/share/isg/nvidia-compute-policy.sh` (priority `210`, never installed by RPM `%post`) defining `type isg_compute_nv_t, domain, isg_unit_domain, isg_compute_domain, isg_compute_hw_domain;` and `role system_r types isg_compute_nv_t;` (required for `SELinuxContext=system_u:system_r:isg_compute_nv_t:s0`, cf. `isg.te:74`).
     - Ship an **opt-in** drop-in template `/usr/share/isg/compute-nvidia-proprietary.conf` (analogous to `/usr/share/isg/sim.conf` at `isg.spec:122,288`) that the administrator installs into `/etc/systemd/system/isg-compute@.service.d/nvidia-proprietary.conf`, overriding `SELinuxContext=system_u:system_r:isg_compute_nv_t:s0`.
     - *EL8/9/10 verification note*: Confirm in VM tests that systemd evaluates `isgd_t` `isg_compute_unit_t:service` checks against `/usr/lib/systemd/system/isg-compute@.service` even when a drop-in exists under `/etc/systemd/system/isg-compute@.service.d/`.

2. **Exact Minimal Device Set & Boot-Order Requirements**:
   - **Include (literal paths for systemd 239 compatibility)**:
     - `/dev/nvidiactl` (char `195:255`) — mandatory RM control/session entry point.
     - `/dev/nvidia0` .. `/dev/nvidia15` (char `195:0..15`, or site-trimmed to actual GPU count) via `BindPaths=-/dev/nvidia<N>` + literal `DeviceAllow=/dev/nvidia<N> rw`. **Do NOT use `DeviceAllow=char-nvidia-frontend rw`**: unlike `isgd.service:28`, `char-nvidia-frontend` opens all 256 minors of major `195`, unnecessarily exposing `/dev/nvidia-modeset` (`195:254`).
     - `/dev/nvidia-uvm` (dynamic major, minor `0`) — **conditional on stock `v0.4.0` baseline `openat` trace**: include ONLY if baseline receipts prove headless Vulkan 1.1 compute (`stress.spv`) opens `/dev/nvidia-uvm` on target driver branches (`535`/`570`/`580+`). Because `isg-compute` has `NoNewPrivileges=yes`, `ProtectKernelModules=yes`, and no `bin_t` execute, it cannot invoke `nvidia-modprobe`; if required, document pre-loading `nvidia_uvm` at boot (`modules-load.d` / `nvidia-modprobe -u -c=0`) so `/dev/nvidia-uvm` exists before activation.
     - Retain base `BindPaths=-/dev/dri/renderD128..191` + `DeviceAllow` so `VK_EXT_physical_device_drm` identity resolution (`device.rs:56-69`) and mixed AMD+NVIDIA hosts keep working (matched by the shared `dri_device_t` `0x6400-0x64ff` + loader/sysfs/udev rules on `isg_compute_hw_domain`).
   - **Explicitly Exclude**:
     - `/dev/nvidia-modeset` (`195:254`) — headless compute creates zero WSI/swapchain surfaces.
     - `/dev/nvidia-uvm-tools` — profiling/debug tool node, not needed for compute.
     - `/dev/nvidia-caps/*` — MIG/fabric/IMEX capability nodes, not needed for standard compute.
     - `/dev/dri/card*`, `/dev/kfd`, `/dev/mem`, `/dev/port`.

3. **`xserver_misc_device_t` Ioctl Allowlist & Honest NVML Control-Path Boundary**:
   - **Role binding & ioctl allowlist in `isg_nvidia_compute.te` for `isg_compute_nv_t`**:
     ```te
     role system_r types isg_compute_nv_t;
     # Inherits isg.te:236-238,244-245,252 and isg.te:269-277 (root_t/var_run_t/tmpfs_t/
     # device_t/etc_t/usr_t/lib_t/sysfs_t/udev_var_run_t + dri_device_t allowxperm 0x6400-0x64ff)
     # via isg_compute_hw_domain (or declare isg.te:269-277 explicitly on isg_compute_nv_t here).
     allow isg_compute_nv_t xserver_misc_device_t:chr_file { getattr ioctl map open read write };
     allowxperm isg_compute_nv_t xserver_misc_device_t:chr_file ioctl { 0x4600-0x46ff };
     # Only if physical baseline receipts empirically confirm /dev/nvidia-uvm is opened:
     # append the exact audited UVM low-16-bit ioctl xperm set captured in Enforcing baseline logs
     # (e.g., UVM_INITIALIZE 0x30000001 -> low-16 xperm 0x0001; do NOT guess unverified ranges).
     allow isg_compute_nv_t proc_t:dir { getattr open read search };
     allow isg_compute_nv_t proc_t:file { getattr open read };
     allow isg_compute_nv_t etc_t:lnk_file { getattr read };
     ```
   - **Critical Security Honesty — Why Ioctl Filtering Alone Cannot Separate NVML from Vulkan**:
     - Both NVML (`libnvidia-ml.so.1`) and NVIDIA Vulkan (`libGLX_nvidia.so.0`) multiplex commands over `/dev/nvidiactl` + `/dev/nvidia<N>` via the same `NV_ESC_RM_CONTROL` ioctl (`0x462a`, magic `'F'`). Neither `DeviceAllow` nor SELinux `allowxperm` inspects the inner RM command payload.
     - Therefore, blocking the worker from mutating GPU power/clock/fan/persistence state relies on **four orthogonal boundaries**:
       1. **Zero capabilities & non-root UID**: `User=isg-compute`, `CapabilityBoundingSet=`, `AmbientCapabilities=`, `NoNewPrivileges=yes`, and zero SELinux `capability` grants (`sys_admin` strictly absent on `isg_compute_nv_t`, unlike `isgd_t` at `isg.te:210`). NVIDIA's kernel RM enforces `capable(CAP_SYS_ADMIN)` on admin mutations (power cap, clock offsets, locked clocks, fan overrides, reset; cf. `isgd.service:24`).
       2. **Socket & bus isolation**: `TemporaryFileSystem=/run:ro` + `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus` + `PrivateNetwork=yes` block `/run/isg/isgd.sock`, `/run/nvidia-persistenced/socket`, and D-Bus.
       3. **Zero state/config write access**: `ProtectSystem=strict`, `ProtectHome=yes`, and `isg_compute_nv_t` denied all `isgd_state_t`/`isgd_conf_t` writes.
       4. **Explicit Residual Risk Acknowledgment**: Opting into Option B still exposes the **unprivileged** NVIDIA RM ioctl surface across all bound `/dev/nvidia0..N` nodes (non-root RM queries, compute context allocation on sibling NVIDIA GPUs, and kernel `nvidia.ko` attack surface, plus any non-root controls if the site relaxed `NVreg` module parameters). This is why Option B MUST remain opt-in only.

4. **MDWE (`MemoryDenyWriteExecute`) & SELinux `execmem` — Two-Tier Baseline-Gated Sub-Design**:
   - **Sub-Tier B1 (Preferred — Zero W^X Relaxation)**: If stock `v0.4.0` baseline receipts prove target NVIDIA drivers (`535`/`570`/`580+`) execute headless `stress.spv` cleanly with `MemoryDenyWriteExecute=yes` and zero `execmem` AVCs, the drop-in keeps `MemoryDenyWriteExecute=yes` and `isg_nvidia_compute.pp` grants **no** `execmem`.
   - **Sub-Tier B2 (Fallback Only If Baseline Receipts Prove `EPERM` or `execmem` AVC)**: Opt-in drop-in explicitly adds `MemoryDenyWriteExecute=no` AND `isg_nvidia_compute.pp` adds `allow isg_compute_nv_t self:process execmem;` (never on `isg_compute_t`), documented as an explicit proprietary-ICD security relaxation contained by single-job process lifetime, empty capabilities, `NoNewPrivileges=yes`, `PrivateNetwork=yes`, and Section 3.2 cgroup quotas.

   **Concrete Opt-In Drop-In Sketch (`/usr/share/isg/compute-nvidia-proprietary.conf`)**:
   ```ini
   # Opt-in overlay for hosts using NVIDIA's proprietary Vulkan ICD.
   # Install ONLY after loading isg_nvidia_compute.pp (priority 210) on SELinux hosts.
   [Service]
   SELinuxContext=system_u:system_r:isg_compute_nv_t:s0
   # Uncomment ONLY if physical baseline receipts / driver branch require JIT/trampoline W^X (Sub-Tier B2):
   # MemoryDenyWriteExecute=no
   BindPaths=-/dev/nvidiactl
   BindPaths=-/dev/nvidia0 -/dev/nvidia1 -/dev/nvidia2 -/dev/nvidia3
   BindPaths=-/dev/nvidia4 -/dev/nvidia5 -/dev/nvidia6 -/dev/nvidia7
   BindPaths=-/dev/nvidia8 -/dev/nvidia9 -/dev/nvidia10 -/dev/nvidia11
   BindPaths=-/dev/nvidia12 -/dev/nvidia13 -/dev/nvidia14 -/dev/nvidia15
   # Include -/dev/nvidia-uvm ONLY if physical baseline receipts confirm headless compute opens it:
   # BindPaths=-/dev/nvidia-uvm
   DeviceAllow=/dev/nvidiactl rw
   DeviceAllow=/dev/nvidia0 rw
   DeviceAllow=/dev/nvidia1 rw
   DeviceAllow=/dev/nvidia2 rw
   DeviceAllow=/dev/nvidia3 rw
   DeviceAllow=/dev/nvidia4 rw
   DeviceAllow=/dev/nvidia5 rw
   DeviceAllow=/dev/nvidia6 rw
   DeviceAllow=/dev/nvidia7 rw
   DeviceAllow=/dev/nvidia8 rw
   DeviceAllow=/dev/nvidia9 rw
   DeviceAllow=/dev/nvidia10 rw
   DeviceAllow=/dev/nvidia11 rw
   DeviceAllow=/dev/nvidia12 rw
   DeviceAllow=/dev/nvidia13 rw
   DeviceAllow=/dev/nvidia14 rw
   DeviceAllow=/dev/nvidia15 rw
   # DeviceAllow=/dev/nvidia-uvm rw
   ```

##### Deep Dive — Option C (Clean `Unsupported` vs `WorkerExit` Separation in `fence.rs` & `device.rs`)

Option C resolves Barrier #6 cleanly without changing the wire protocol (`StressStatus` / `TerminationReason` unchanged) and without tripping any SELinux AVCs:

1. **Split Vulkan error classification by lifecycle stage (`crates/isg-compute-worker/src/fence.rs`)**:
   - Keep `classify_vk(error: vk::Result) -> TerminationReason` strict for all **post-discovery** calls (`create_device` at `device.rs:231`, `buffers.rs`, `vulkan.rs`, `fence.rs`): `ERROR_INITIALIZATION_FAILED` remains **`TerminationReason::WorkerExit`**, because once a physical GPU was enumerated and matched, a subsequent initialization failure indicates an unexpected driver/runtime/MDWE fault rather than missing device access.
   - Add a discovery-phase helper `classify_vk_discovery(error: vk::Result, vendor: Option<GpuVendor>, probe: &DeviceAccessProbe) -> TerminationReason` used **only** at `device.rs:180` (`create_instance`) and `device.rs:184` (`enumerate_physical_devices`):

   ```rust
   // crates/isg-compute-worker/src/fence.rs (design sketch)
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub(crate) struct DeviceAccessProbe {
       pub(crate) readable_render_nodes: usize,
       pub(crate) inaccessible_render_nodes: usize,
       pub(crate) nvidia_ctl_present: bool,
   }

   pub(crate) fn classify_vk_discovery(
       error: vk::Result,
       vendor: Option<GpuVendor>, // None for Target::Software
       probe: &DeviceAccessProbe,
   ) -> TerminationReason {
       if error != vk::Result::ERROR_INITIALIZATION_FAILED {
           return classify_vk(error);
       }
       match vendor {
           // Proprietary NVIDIA ICD blocked by PrivateDevices=yes (no /dev/nvidiactl),
           // or no RW render node available on host (headless / root:video group EACCES).
           Some(GpuVendor::Nvidia) if !probe.nvidia_ctl_present => TerminationReason::Unsupported,
           Some(_) if probe.readable_render_nodes == 0 => TerminationReason::Unsupported,
           None => TerminationReason::Unsupported, // software self-check with broken/missing CPU ICD
           // Required device node(s) ARE present & RW-accessible, yet vkCreateInstance or
           // vkEnumeratePhysicalDevices still failed (e.g., MDWE EPERM / ICD internal fault).
           Some(_) => TerminationReason::WorkerExit,
       }
   }
   ```

2. **Zero-AVC Error-Path Probing (`crates/isg-compute-worker/src/device.rs`)**:
   - Execute `DeviceAccessProbe::collect()` **strictly on the `Err(vk::Result::ERROR_INITIALIZATION_FAILED)` path** (zero overhead on healthy runs).
   - **Zero-AVC guarantee**:
     - Check `nvidia_ctl_present` via `std::fs::read_dir("/dev")` scanning entry filenames for `"nvidiactl"` (`getdents64` requires only `device_t:dir { getattr open read search }`, already granted at `isg.te:270`, and performs **no `stat`/`getattr`** on `/dev/nvidiactl`, so it triggers **0 SELinux AVCs** even on a misconfigured host where `/dev/nvidiactl` exists without SELinux allowance!).
     - Check render nodes via `std::fs::read_dir("/dev/dri")` (`device_t:dir read`) + `libc::access(path, R_OK | W_OK)` only on `renderD[0-9]+` entries (`dri_device_t` already granted at `isg.te:276`). Count `readable_render_nodes` vs `inaccessible_render_nodes` (`EACCES`/`EPERM`).
     - **Do NOT probe MDWE by calling `mmap(PROT_READ|PROT_WRITE|PROT_EXEC)`**: doing so would intentionally fire an SELinux `execmem` AVC or seccomp audit record! Instead, log the Vulkan stage (`create_instance`, `enumerate_physical_devices`, `create_device`), raw `vk::Result`, mapped `TerminationReason`, and `DeviceAccessProbe` counts to `stderr` (`StandardError=journal` at `isg-compute@.service:17`) in a single privacy-safe line (no hostnames/paths beyond `/dev/dri/renderD*` counts).

3. **Resulting Failure-Classification Matrix**:
   | Scenario | Observed Failure Point | Mapped `TerminationReason` | Journald Diagnostic (`stderr`) |
   |---|---|---|---|
   | Proprietary NVIDIA GPU under Option A (`PrivateDevices=yes`, no `/dev/nvidiactl`) | `create_instance` / `enumerate_physical_devices` -> `ERROR_INITIALIZATION_FAILED` (or `INCOMPATIBLE_DRIVER` / empty list) | **`Unsupported`** | `stage=enumerate_physical_devices vk=ERROR_INITIALIZATION_FAILED mapped=Unsupported nvidia_ctl_present=false` |
   | AMD/NVK host where `/dev/dri/renderD*` is `root:video` (`EACCES`) | `create_instance` / `enumerate_physical_devices` -> `ERROR_INITIALIZATION_FAILED` (or empty list) | **`Unsupported`** | `stage=enumerate_physical_devices mapped=Unsupported readable_render=0 inaccessible_render=N (check render/video group)` |
   | Option B NVIDIA host (or AMD host) with RW device nodes, ICD fails init due to MDWE `EPERM` | `create_instance` / `enumerate_physical_devices` / `create_device` -> `ERROR_INITIALIZATION_FAILED` | **`WorkerExit`** | `stage=create_instance\|create_device vk=ERROR_INITIALIZATION_FAILED mapped=WorkerExit nodes_accessible=true` |
   | ICD crashes with `SIGSEGV`/`SIGABRT`/`SIGSYS` under MDWE before `Final` | Broker reads EOF / abnormal `ExecMainCode` (`stress_transport04.rs`) | **`WorkerExit`** | Kernel/systemd signal status in journal |

#### 3.1.3 Recommended Post-Baseline Decision Path
1. **Unconditional post-baseline step**: Implement **Option C** (`fence.rs`/`device.rs`), add `__GL_SHADER_DISK_CACHE=0` to `isg-compute@.service:31`, and keep **Option A** as the immutable default confinement of `isg-compute@.service` and `isg_compute_t`.
2. **Post-baseline product gate for Option B**: Only build and ship the opt-in **Option B** overlay (`isg_nvidia_compute.pp` + `compute-nvidia-proprietary.conf`) if maintainers require `vulkan_hardware` stress on proprietary-driver NVIDIA hosts after inspecting stock `v0.4.0` baseline receipts; choose Sub-Tier B1 over B2 unless baseline receipts empirically demonstrate an MDWE/`execmem` failure.

---

### 3.2 Worker Process Resource Quotas

#### 3.2.1 Exact Separation of the Three Resource Budgets

[Compute Worker](V04-COMPUTE-WORKER.md) and [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md) separate logical work caps from OS process memory limits. `v0.4.0` currently leaves `isg-compute@.service` with **no** `MemoryHigh=`, `MemoryMax=`, `TasksMax=`, `CPUQuota=`, or `LimitNOFILE=` (only `RuntimeMaxSec=61min`, `TimeoutStopSec=3s`, `LimitCORE=0` at `:20-26`, in sharp contrast to `docs/examples/isg-plugin-labpsu.service:23-25`). The three budgets govern completely different domains:

| Budget Layer | Authoritative Source & Exact Bound | Physical / OS Resource Controlled | Why It Cannot Substitute for the Others |
|---|---|---|---|
| **1. Logical Stream Cap** | `crates/isg-protocol/src/v04/mod.rs:14,162-164`, `docs/V04-COMPUTE-WORKER.md:37`<br>`expected_min_work <= 2^30` (`1,073,741,824` `u32` words) = **4 GiB** streamed payload (**8 GiB** read+write bandwidth via `bytes_for_work = words * 8`); wall time `<= 3,600,000 ms` (`RuntimeMaxSec=61min`). | Total verified work streamed across up to `16,384` sequential batches (`vulkan.rs:374-450`). | Memory footprint is **$O(1)$** above `65,536` words because the 4 buffers are reused synchronously per batch. Using `4G` as `MemoryMax=` would permit multi-GiB ICD memory leaks before containment. |
| **2. Vulkan Buffer Cap** | `crates/isg-compute-worker/src/vulkan.rs:20,44-49` (`MAX_BATCH_WORDS = 65_536`), `buffers.rs:12,90-145` (`MAX_ALLOCATED = 8 MiB`), `device.rs:147-164` (`heap_allowances`).<br>4 dedicated reusable buffers (`UPLOAD`, `SOURCE`, `DESTINATION`, `READBACK`), `<= 256 KiB` logical each (**1 MiB** sum unaligned; **8 MiB** aligned total ceiling); per-heap `<= heap.size / 8`; with `VK_EXT_memory_budget`, also `<= (budget - usage) - min(budget / 8, 64 MiB)`. | Only explicit worker `vkAllocateMemory` calls (2 `DEVICE_LOCAL` VRAM buffers + 2 `HOST_VISIBLE` staging buffers, $\le 4\text{–}8\text{ MiB}$ combined) plus fixed small Vulkan handles and 1,776 B `stress.spv`. | Completely invisible to `buffers.rs`: `libvulkan.so.1` + ICD shared objects (`libvulkan_radeon.so`, `libLLVM*.so`, `libGLX_nvidia.so.0`, `libnvidia-glcore.so`), ICD shader-compiler heaps, GEM/TTM/RM host shadow pages, glibc arenas, and ICD worker threads. Setting `MemoryMax=64M` (like `labpsu`) would OOM-kill real Vulkan ICDs during `vkCreateInstance`/`vkCreateComputePipelines`. |
| **3. Total OS Process Cgroup Budget** | **Unbounded in `v0.4.0`** (`isg-compute@.service`).<br>Runtime composition: Rust ELF + 3 worker threads (`main`, `worker-control` `transport.rs:53-54`, `worker-watchdog` `watchdog.rs:20-21`) + `libvulkan` + ICD `.so` file cache/text/BSS + ICD compiler peak heap + ICD thread pool + 2 host staging buffers + kernel slab/thread stacks/page tables + open FDs (`renderD*`, syncobjs, `/sys`, `/run/udev/data`). | Actual kernel cgroup enforcement (`memory.high`/`memory.max` or cgroup v1 `memory.limit_in_bytes`, `pids.max`, `cpu.max`/`cpu.cfs_quota_us`, `RLIMIT_NOFILE`). | Only cgroup/rlimit controls contain ICD leaks, thread-pool runaway on high-core hosts, CPU spin, and FD exhaustion. *(Note: discrete `DEVICE_LOCAL` VRAM is not charged to host memcg, except on APUs/unified memory or GTT bounce pages.)* |

#### 3.2.2 Stock `v0.4.0` Baseline Profiling Protocol

Before committing final quota numbers, run baseline profiling on unmodified `v0.4.0` across representative hardware classes:

1. **Hardware & ICD Coverage Matrix**:
   - **AMD Discrete (Mesa RADV/ACO)**: RDNA 2/3/4 (both 256 MiB BAR and Resizable BAR) on Rocky 8.10 (cgroup v1, Mesa 23.x), Rocky 9.9, Rocky 10.3, Ubuntu 24.04 (cgroup v2).
   - **AMD APU / Unified Memory (Mesa RADV)**: verifies whether shared-RAM `DEVICE_LOCAL` allocations charge to `memory.peak`.
   - **LLVM-Backed / Alternate ICDs (if present)**: AMDVLK / Mesa LLVM fallback (high `libLLVM` mapped `.so` + compiler arena peak).
   - **NVIDIA Open-Source (Mesa NVK)** (if tested) and **NVIDIA Proprietary (`535`/`570`/`580+`)** (first under stock `v0.4.0` for confinement receipt; separately in an isolated lab test only if evaluating Option B).
   - **High-Core-Count Workstation (`>= 64` to `256` logical CPUs)**: critical to detect ICD thread pools that scale with `nproc` (e.g., `u_queue`/LLVM/driver workers), which would otherwise fail with `pthread_create -> EAGAIN` under a small `TasksMax=`.
2. **Workload Sweep & Leak-Slope Check**:
   - **Init/compile peak**: `expected_min_work=65536` and `65539` (`vram` and `interconnect`).
   - **Sustained streaming (leak check)**: `expected_min_work=16777216` (256 batches = 64 MiB streamed) and `268435456` (4,096 batches = 1 GiB streamed) on both `vram` and `interconnect`. Assert RSS growth slope $\Delta\text{VmRSS}/\Delta\text{batches} \approx 0$ after batch 10.
3. **Exact Kernel Metrics to Capture**:
   - Because `isg-compute@.service:5` sets `CollectMode=inactive-or-failed`, systemd discards the instance cgroup immediately on exit. During a 10–30 s baseline capture run, sample every 50 ms (read-only) from the live worker cgroup and `/proc/<pid>`:
     - **Memory**: cgroup v2 `memory.peak` (exact kernel HWM including anon + file page cache + kernel slab/stacks — superior to `/proc` polling which misses transient shader-compile peaks!) and `memory.stat` (`anon`, `file`, `kernel_stack`, `slab`); on EL8 cgroup v1, `memory.max_usage_in_bytes`; plus `/proc/<pid>/status` (`VmHWM`, `VmRSS`, `RssAnon`, `RssFile`, `VmSwap`).
     - **Threads**: cgroup v2 `pids.peak` (Linux 6.x) or sampled max `Threads` from `/proc/<pid>/status` + `pids.current`.
     - **CPU & Throttling**: `cpu.stat` (`usage_usec`, `nr_throttled`, `throttled_usec`) and `interconnect_gb_s` variance across repeated runs.
     - **File Descriptors & Mappings**: peak `ls /proc/<pid>/fd | wc -l` and loaded ICD sizes in `/proc/<pid>/maps`.
     - **Phase Latencies**: `t_connect_to_ready_ms`, `t_exec_ms`, `t_final_to_exit_ms` (cross-feeds Section 4 `EXIT_GRACE` tuning).

#### 3.2.3 Post-Baseline Systemd Quota Formulas & Provisional Targets

Let $M_{\text{peak}}$ be the worst-case observed cgroup `memory.peak` (anon + file cache + kernel) across all qualified ICDs/distros, $T_{\text{peak}}$ be max observed `pids.peak`/`Threads` (including 64–256T workstations), and $F_{\text{peak}}$ be max observed open FDs (scaled for multi-GPU enumeration):

| Directive | Safety-Margin Formula | Provisional Post-Baseline Default Target (`isg-compute@.service`) | EL8 (systemd 239 / cgroup v1) & EL9/10/Ubuntu (cgroup v2) Notes |
|---|---|---|---|
| `MemoryAccounting=yes`<br>`TasksAccounting=yes`<br>`CPUAccounting=yes` | Always enable explicitly. | Enabled unconditionally. | Required on EL8 systemd 239 so cgroup accounting is active consistently across all 4 matrix targets. |
| `MemoryHigh=` | $\max\!\big(256\text{M},\; \text{ceil}_{64\text{M}}(2.0 \times M_{\text{peak}} + 64\text{M})\big)$ | **`512M`** *(Option B drop-in override to `768M` only if baseline receipts record $M_{\text{peak}} > 224\text{M}$)* | Enforced as `memory.high` reclaim/throttle pressure on cgroup v2 (EL9/10/Ubuntu); supported in systemd 231+ syntax and safely ignored on cgroup v1 (EL8) with zero `systemd-analyze verify` warnings. |
| `MemoryMax=` | $\max\!\big(512\text{M},\; \text{ceil}_{64\text{M}}(3.0 \times M_{\text{peak}} + 128\text{M})\big)$<br>with invariants $M_{\max} \ge 1.5 \times M_{\text{high}}$ and $M_{\max} \le 2048\text{M}$ | **`768M`** *(Option B override to `1G` only if baseline receipts record $M_{\text{peak}} > 224\text{M}$)* | Hard OOM-kill ceiling on both cgroup v1 (`memory.limit_in_bytes`) and cgroup v2 (`memory.max`). >3× typical RADV/ACO (~80–150 MiB), >2.5× LLVM-linked Mesa (~250 MiB), and <1/5th of the 4 GiB logical stream cap. |
| `MemorySwapMax=` | `0` (fixed) | **`0`** | Prevents a leaking ICD from thrashing host swap instead of terminating promptly at `MemoryMax=`. Supported since systemd 232 (cgroup v2; safely ignored on cgroup v1). |
| `TasksMax=` | $\max\!\big(64,\; \text{ceil}_{16}(2.0 \times T_{\text{peak}} + 16)\big)$, capped $\le 256$ | **`128`** *(raise to `256` only if baseline capture on 128–256T hosts sees $T_{\text{peak}} > 56$; tighten to `64` if all ICDs stay $\le 24$)* | Counts `pids.max`: 3 worker threads + ICD pool. High enough to prevent `EAGAIN` on 64–128C workstations while stopping runaway thread bombs. |
| `CPUQuota=` | $\max(200\%,\; 100\% \times \lceil 1.5 \times C_{\text{avg}} \rceil)$ | **`200%`** (= 2 logical CPU cores max) | **Critical**: Never set `< 100%` (unlike `labpsu`'s `20%`), because CFS throttling mid-batch stalls `vkQueueSubmit`/`vkWaitForFences` inside `host_window` (`vulkan.rs:386-417`), corrupting `interconnect_gb_s`! `200%` gives 100% unthrottled core to the single-threaded batch loop + 1 full spare core for ICD compile/submit threads (`nr_throttled == 0` verified during baseline capture) while capping runaway multi-thread ICD spins to 2 cores on 64–256T servers. |
| `LimitNOFILE=` | $\max\!\big(512,\; \text{ceil}_{\text{pow2}}(4 \times F_{\text{peak}})\big)$ | **`1024:1024`** | Comfortably covers 5 base FDs + enumeration across up to 64 `renderD*` nodes + syncobjs/eventfds + transient `.so`/sysfs reads, while lowering EL9/10/Ubuntu's default `524288` hard limit to contain FD leaks. |

- **Socket concurrency parity**: `packaging/systemd/isg-compute.socket` inherits systemd's default `MaxConnections=64`, matching both the 64-node `renderD128..191` bind range and `stress04.rs:11` (`MAX_RETAINED_RUNS = 64`), while `stress04.rs` already limits concurrency to at most 1 active job per physical GPU BDF. Documenting `MaxConnections=64` explicitly in `isg-compute.socket` is optional audit clarity without changing behavior.
- **OOM-kill fail-closed behavior**: If a runaway ICD hits `MemoryMax=`, systemd terminates the worker cgroup (`Result=oom-kill`, `ExecMainCode=killed`, `ExecMainStatus=9`). `stress_physical04.rs` + `stress_transport04.rs` observe EOF / non-clean exit and latch `TerminationReason::WorkerExit` with `passed: false`, releasing the BDF only after empty-cgroup confirmation. (Mapping systemd `Result=oom-kill` to `TerminationReason::OutOfMemory` is an optional future refinement, not required for safety.)

---

### 3.3 `render` vs `video` Group Compatibility

#### 3.3.1 Root Cause & Privilege Boundary Analysis

In `v0.4.0`, four components enforce a strict `render`-only group model:
1. `packaging/systemd/isg-compute@.service:9-11`: `User=isg-compute`, `Group=isg-compute`, `SupplementaryGroups=render`.
2. `packaging/rpm/isg.spec:160-194` (`%pre`): creates `isg-admin`, `render`, `isg-compute` with distinct nonzero GIDs and **aborts install/upgrade** if `id -G isg-compute` contains any GID other than `compute_gid` or `render_gid` (`L189-194`).
3. `packaging/deb/postinst:20-58`: identical strict NSS group check (`L51-57`), rejecting any unexpected supplementary GID.
4. `scripts/test-installed-compute.py:51-58,71-72`: asserts the live worker's `/proc/<pid>/status` `Groups:` is strictly `{isg-compute, render}`.

On Linux distributions or custom udev configurations (older enterprise images, custom ROCm/site rules, container/passthrough setups) where `/dev/dri/renderD*` is owned by `root:video` (`0660`) instead of `root:render`:
- The confined worker gets `EACCES` opening `/dev/dri/renderD*` and cannot run hardware Vulkan workloads.
- If an admin naively runs `usermod -aG video isg-compute`, **the next RPM/DEB upgrade fails in `%pre`/`postinst`**, AND `isg-compute` inherits `video` globally in NSS outside systemd's sandbox.

**Privilege Difference (`render` vs `video`)**:
- `render` grants access strictly to headless GPU render/compute nodes (`/dev/dri/renderD*`, `/dev/kfd`).
- `video` additionally grants host-wide DAC access to KMS/display primary nodes (`/dev/dri/card*`), V4L2 webcams/capture devices (`/dev/video*`, `/dev/media*`), framebuffers (`/dev/fb*`), and backlight sysfs (`/sys/class/backlight/*`).

#### 3.3.2 Mechanism Comparison & Recommended Design

| Option | Mechanism | Breaks `%pre`/`postinst`? | Modifies Host `/dev/dri`? | Privilege Impact | Verdict |
|---|---|---|---|---|---|
| **1. Unit-Scoped Opt-In systemd Drop-In** *(Recommended)* | Ship `/usr/share/isg/compute-video-group.conf` containing `SupplementaryGroups=video` (appends to base `render`), installed manually by admin into `/etc/systemd/system/isg-compute@.service.d/video-group.conf` ONLY on `root:video` hosts. Keep `/etc/group` (NSS) 100% free of `video` for `isg-compute`. | **No** (`isg.spec:%pre` & `deb/postinst` remain 100% strict and unchanged!) | **No** (preserves `V04-PACKAGING.md:15`). | **Minimal & Sandbox-Bound**: Zero change on standard `root:render` hosts. Even on opted-in `root:video` hosts, 4 independent sandbox layers still block every non-render `video` device: (1) `PrivateDevices=yes` hides `/dev/dri/card*`, `/dev/video*`, `/dev/fb*`; (2) `DevicePolicy=closed` + literal `renderD128..191` `DeviceAllow` blocks other majors/minors; (3) `ReadOnlyPaths=/sys` + `ProtectSystem=strict` blocks backlight/sysfs writes; (4) SELinux `isg_compute_t` allows only `dri_device_t` (not `v4l_device_t`/`framebuf_device_t`). | **RECOMMENDED** |
| **2. Site-Local udev POSIX ACL** *(Documented Alternative)* | Admin adds site udev rule running `setfacl -m u:isg-compute:rw /dev/dri/renderD*`. | **No**. | **Yes** (adds ACL on host `/dev/dri/renderD*`). | Narrowest DAC scope (no `video` GID even inside unit), but requires `acl` package (not a core dep), risks early-boot udev race before UID lookup, and violates `V04-PACKAGING.md:15` if packaged active. | **Site-local alternative only** (document, do not ship active) |
| **3. Unconditional `SupplementaryGroups=render video` or `usermod -aG video`** | Put `video` directly in base `isg-compute@.service` or `/etc/group`. | NSS breaks `%pre`/`postinst`; base unit breaks minimal hosts lacking a `video` group (`216/GROUP` on systemd 239). | **No**. | Over-privileges all default `root:render` hosts; NSS membership leaks `video` outside the sandbox. | **REJECTED** |

#### 3.3.3 Exact Packaging, Test & Diagnostic Updates

1. **Packaged Drop-In Template (`/usr/share/isg/compute-video-group.conf`, mode `0644`, packaged in both RPM `isg.spec` and DEB `packaging/deb/build.sh`, analogous to `/usr/share/isg/sim.conf`)**:
   ```ini
   # Opt-in ONLY for hosts where udev assigns /dev/dri/renderD* to group `video`.
   # Do NOT add isg-compute to group `video` in /etc/group (rejected by RPM/DEB identity checks).
   # Install to /etc/systemd/system/isg-compute@.service.d/video-group.conf and run:
   #   systemctl daemon-reload
   [Service]
   SupplementaryGroups=video
   ```
   *(Verified systemd semantics across systemd 239, 252, and 257: a non-empty `SupplementaryGroups=video` in a drop-in appends `video` to the base unit's `SupplementaryGroups=render`, yielding effective supplementary groups `{isg-compute, render, video}` without overriding `render`. Prerequisite check documented for admin: `getent group video` must exist with a distinct nonzero GID != `isg-admin` / `isg-compute`.)*
2. **Installer Scriptlets (`packaging/rpm/isg.spec:189-194`, `packaging/deb/postinst:51-57`)**:
   - **Zero relaxation**. Keep asserting `id -G isg-compute` contains only `{compute_gid, render_gid}`. Optionally add a helpful stderr hint in the error message: `"(use an opt-in systemd drop-in instead of adding isg-compute to /etc/group)"`.
3. **Installed Compute Verification (`scripts/test-installed-compute.py:51-58,71-72,94-100`)**:
   - Keep default behavior strictly requiring `extra <= {group, render}` and `render in extra`.
   - Add an explicit opt-in CLI flag `--allow-video-group` for testing hosts with `video-group.conf` installed: when set, verify (a) `video` GID is nonzero and distinct from `{0, isg-admin, isg-compute, render}`, (b) `id -G isg-compute` in NSS STILL excludes `video`, (c) live worker `Groups:` is strictly `{group, render, video}`, AND (d) extend the hidden-path negative assertions at `L94-100` to also confirm `dev/dri/card0`, `dev/video0`, and `dev/fb0` raise `FileNotFoundError` inside `/proc/<pid>/root`.
4. **Runtime Error Diagnostic (coupled with Section 3.1 Option C)**:
   - When `DeviceAccessProbe` observes `readable_render_nodes == 0 && inaccessible_render_nodes > 0`, `device.rs` logs a clear journald message pointing operators to `/dev/dri/renderD*` group ownership and `/usr/share/isg/compute-video-group.conf`, while cleanly returning `TerminationReason::Unsupported`.

---

### 3.4 Verification Gates & Mutation-Test Matrix

Every guard introduced by Sections 3.1–3.3 requires explicit mutation verification (break guarded invariant -> confirm failure -> restore intact tree -> confirm pass):

| Area | Verification Check | Mutation Test (Break -> Must Fail -> Restore -> Must Pass) |
|---|---|---|
| **3.1 Option A + `__GL_SHADER_DISK_CACHE=0`** | Static unit assertion + `test-installed-compute.py` + `check-compute-policy.py` (offline + EL8/9/10 Enforcing). | (1) Remove `__GL_SHADER_DISK_CACHE=0` from `isg-compute@.service` -> static unit regression test fails -> restore -> passes. (2) Temporarily add `xserver_misc_device_t` allow rule to `isg_compute_t` -> `check-compute-policy.py:95-97` fails -> revert -> passes. |
| **3.1 Option B (if adopted)** | New `packaging/selinux/check-nvidia-compute-policy.py` (offline `checkpolicy`+`setools` & live Enforcing) verifying: (a) base `isg_compute_t` still denied `xserver_misc_device_t`/`execmem`/`proc_t`; (b) `isg_compute_nv_t` denied `capability` (`sys_admin`, `kill`, `dac_override`), `isgd_socket_t`, `isgd_state_t`, `dbus`, `bin_t:execute`; (c) `xserver_misc_device_t` `allowxperm` strictly matches audited set; (d) `test-installed-compute.py --nvidia-proprietary` verifies `/dev/nvidia-modeset`, `/dev/nvidia-uvm-tools`, `/run/isg/isgd.sock` absent in worker `/proc/<pid>/root`. | (1) Grant `sys_admin` or `isgd_socket_t:sock_file write` to `isg_compute_nv_t` -> policy check fails -> revert -> passes. (2) Add `DeviceAllow=char-nvidia-frontend rw` or bind `/dev/nvidia-modeset` to drop-in -> static drop-in & runtime namespace check fails -> revert -> passes. (3) Tamper 1 byte in `isg_nvidia_compute.pp` -> SHA-pinned helper refuses install -> restore -> passes. |
| **3.1 Option C (`fence.rs` / `device.rs`)** | Unit tests for `classify_vk` and `classify_vk_discovery` covering all rows of the failure-classification matrix (NVIDIA + `!nvidia_ctl_present` -> `Unsupported`; AMD + `readable_render == 0` -> `Unsupported`; NVIDIA/AMD + accessible nodes + `ERROR_INITIALIZATION_FAILED` -> `WorkerExit`; post-discovery `classify_vk(ERROR_INITIALIZATION_FAILED)` -> `WorkerExit`; zero-AVC `read_dir("/dev")` unit test on mock dir). | Temporarily map `ERROR_INITIALIZATION_FAILED` unconditionally to `Unsupported` in `classify_vk` -> post-discovery MDWE/device-init unit test fails -> restore stage split -> passes. |
| **3.2 Resource Quotas** | (1) `systemd-analyze verify` on EL8 (systemd 239), EL9 (252), EL10 (257), Ubuntu 24.04; (2) static unit check asserting `MemoryHigh=`, `MemoryMax=`, `MemorySwapMax=0`, `TasksMax=`, `CPUQuota=`, `LimitNOFILE=` present and `MemoryMax < 4G` & `CPUQuota >= 100%`; (3) live VM test confirming `systemctl show` exposes configured `MemoryMax`/`TasksMax`/`CPUQuota` on activated `isg-compute@*.service`; (4) controlled quota-containment test (temporary low `MemoryMax=` drop-in on a test VM) proving OOM-kill cleanly terminates worker to `WorkerExit` (`passed: false`) and releases BDF. | (1) Remove `MemoryMax=` or set `CPUQuota=20%` in `isg-compute@.service` -> static quota regression check fails -> restore -> passes. (2) Lower temporary test drop-in `MemoryMax=4M` -> worker OOM-killed (`Result=oom-kill`), daemon confirms empty cgroup and reports `WorkerExit` (`passed: false`) without hanging -> remove drop-in -> normal run passes. |
| **3.3 `render` / `video` Compatibility** | (1) Default `test-installed-compute.py` without flag on standard host; (2) VM test installing `compute-video-group.conf` + running `test-installed-compute.py --allow-video-group` verifying `Groups={isg-compute, render, video}`, clean NSS, and hidden `dev/dri/card0`/`dev/video0`/`dev/fb0`; (3) RPM `%pre` / DEB `postinst` negative test. | (1) Run `usermod -aG video isg-compute` on test VM -> RPM `%pre` / DEB `postinst` AND `test-installed-compute.py --allow-video-group` MUST fail -> `gpasswd -d isg-compute video` -> passes. (2) Install `video-group.conf` and run default `test-installed-compute.py` (without `--allow-video-group`) -> MUST fail (proving unexpected `video` group cannot slip in silently) -> remove drop-in -> passes. |

---

## 4. Stress Runtime & Protocol Remediation Design

> **Scope & Invariants Gate ([v0.4 GPU Compute Spec](V04-GPU-COMPUTE-SPEC.md), [Compute Worker](V04-COMPUTE-WORKER.md), & Preserved Code Contracts)**
> Every change in this section preserves:
> 1. **Device Binding**: exact `(bdf, vendor, generation, uuid)` verification; no fallback to GPU 0 or another incarnation; absent sensors remain unavailable (never synthesized as `0`).
> 2. **Bandwidth Units**: `vram_gib_s` in binary GiB/s ($2^{30}$ B/s, `device_timestamp`); `interconnect_gb_s` in decimal GB/s ($10^9$ B/s, `host_round_trip`); `bytes = 8 * completed_work`.
> 3. **Strict Pass Verdict**: `expected_min_work` in `1..=2^30`; `passed = (termination_reason == Completed && expected_min_work > 0 && completed_work >= expected_min_work && data_errors == 0)`; all failure/cancel/timeout terminals retain verified `completed_work` and `data_errors`; public client socket disconnect never cancels a run.
> 4. **Preserved `v0.4.0` Code-Contract Non-Regressions**: `GpuObservation::validate` (`crates/isg-protocol/src/v04/mod.rs:88-96`) and `isg-sim` `Source` retention (`crates/isg-sim/src/sensors.rs:38-86`) are **not** altered (last-reported-value behavior is intentional). `Vulkan::drop` teardown runs **before** `Final` under `plan.timeout_ms`, not under `EXIT_GRACE`.

---

### 4.1 Bug A: `stress.status` / `stress.cancel` Blocked After GPU Loss or Replacement

#### 1. Root Cause, Impact & Edge Cases
- **Daemon dispatch (`crates/isgd/src/gpu04.rs:336-343`)**: `Service::dispatch_v04` executes `self.check_gpu_binding(&q.binding, q.require_sim)?` **before** calling `self.gpu04.stress.status(&q)` and `self.gpu04.stress.cancel(&q)`.
  - On GPU bus loss or card replacement/generation rollover, `check_gpu_binding` (`gpu04.rs:139-167`, `isg-amdgpu/src/sysfs.rs:328-356`) returns `ErrorKind::DeviceLost` (`-32005`) or `ErrorKind::Stale` (`-32010`), short-circuiting before `StressRuns::lookup` (`crates/isgd/src/stress04.rs:103-114`).
  - **User/acceptance impact**:
    1. Destroys observability of preserved failure evidence (`termination_reason: "device_lost"` + partial `completed_work` + `passed: false`) latched by `check_stress_bindings()` (`lifecycle.rs:567`, `gpu04.rs:169-180`), `new_epoch`/`retire_nv`/`retain_nv` (`gpu04.rs:31,43,55`), or worker `VK_ERROR_DEVICE_LOST` (`fence.rs:11`), even when the caller holds the exact original `GpuBinding` returned by `stress.start`.
    2. Blocks immediate operator `stress.cancel` after a GPU drops until the next 100 ms `poll()` tick (`ipc.rs:306`) invalidates the binding.
  - **Already enforced in registry**: `StressRuns::lookup` (`stress04.rs:103-114`) already validates `lookup.validate()?` and authenticates exact `run.0.id == lookup.run_id && run.0.binding == lookup.binding` (returning `ErrorKind::Stale` / `-32010` on any mismatch) and `check_mode`.
- **CLI compounding (`crates/isgctl/src/v04.rs:128-184`, `crates/isgctl/src/args_v04.rs:38-50`)**:
  - `lookup()` (`v04.rs:167`) unconditionally calls `resolve(session, device, require_sim)` (`gpu.observations` for `device: Some(bdf)`).
  - If the GPU dropped (`-32005 DeviceLost` or empty `devices`), `resolve()` fails before `stress.status`/`stress.cancel` is even sent. If the GPU was replaced at the same BDF, `resolve()` returns the **new** generation, causing `StressRuns::lookup` to reject with `-32010 Stale`. Moreover, `resolve()` triggers full sensor + DRM reads (`gpu.observations`) when only a binding is needed.
- **Secondary GUI interaction (`crates/isg-gui/src/views/gpu_stress.rs:302-312, 334-368`)**:
  - `isg-gui` retains the exact original `StressLookup` (`state/gpu.rs:50-51,108-109`), but `Observation` error sets `self.verified = false` (`gpu_stress.rs:337`) and line `350` early-returns before `self.run.can_poll()` (`:362`), and `Inventory` removal invokes `self.run.select(next, simulated)` (`:311`), interrupting polling before the final `device_lost` receipt is fetched.
- **Edge cases**:
  1. `require_sim: true` against a hardware daemon (`self.opts.sim == false`) with an unknown `run_id` MUST still fail with `ErrorKind::Permission` (`-32003`), **not** `Stale` (`-32010`) or `Invalid` (`-32602`) (`crates/isgd/src/tests/v04.rs:414-447`).
  2. `stress.start` (`gpu04.rs:326-335`) MUST keep `check_gpu_binding` + `check_new_gpu_work` + `claim_hardware_controller` — new runs must never start on a lost/stale GPU.
  3. Calling `stress.status` during the `<100 ms` window between bus drop and the next `poll()` tick returns the last in-progress snapshot; the next poll (or worker `ERROR_DEVICE_LOST`) latches `DeviceLost` and subsequent `stress.status` returns the terminal record. Calling `stress.cancel` in that window immediately latches `Cancelled` without waiting for `poll()`.

#### 2. Proposed Code Fix

**(a) `crates/isgd/src/gpu04.rs:336-343`** — Keep `require_gpu_mode`, remove `check_gpu_binding` on `StressStatus`/`StressCancel`:
```rust
            V04Command::StressStatus(q) => {
                self.require_gpu_mode(q.require_sim)?;
                self.gpu04.stress.status(&q).and_then(encode)
            }
            V04Command::StressCancel(q) => {
                self.require_gpu_mode(q.require_sim)?;
                self.gpu04.stress.cancel(&q).and_then(encode)
            }
```
Why this is exact:
- Preserves `tests/v04.rs:414-447` (`require_gpu_mode(true)` on `!self.opts.sim` returns `ErrorKind::Permission` before touching `StressRuns`).
- `V04Command::decode` (`v04/mod.rs:321`) and `StressRuns::lookup` (`stress04.rs:104-113`) enforce `q.validate()?`, exact `(run_id, binding)` equality (never falling back to GPU 0 or a replaced card's binding), and `check_mode`.
- Keeps `StressStatus` read-only and side-effect-free on `GpuState`.

**(b) `crates/isgctl/src/args_v04.rs:38-50` & `crates/isgctl/src/v04.rs:128-184`** — Explicit saved-binding support + safe `resolve()` fallback:
1. Add optional `--binding <JSON|@FILE|->` to `Command::Status` and `Command::Cancel` (parsed via existing `crate::input::document`, `crates/isgctl/src/input.rs:26`):
   - Accept either a raw `GpuBinding` JSON object **or** a saved `StressStatus` JSON receipt (e.g. `--binding @job.json` directly from `docs/HARDWARE-ACCEPTANCE.md:14` `stress start ... > job.json`), extracting `.binding` and validating `binding.validate()?` plus `binding.bdf == device` (and if `StressStatus` JSON, rejecting mismatched `run_id` when present).
2. Add `daemon_mode(session, require_sim) -> Result<bool, Error>` calling read-only `whoami`:
   - If `require_sim && !whoami.sim_mode`, return `Error::Protocol("daemon did not use the requested simulator".into())` **before** dispatching `stress.status`/`stress.cancel` (preserving `v04_wire.rs:315-329` simulator-guard behavior).
3. In `crates/isgctl/src/v04.rs`:
   - **When `--binding` is supplied**: skip `resolve()` entirely; call `daemon_mode(session, require_sim)` to obtain `simulated`; send `StressLookup { binding, run_id, require_sim }` directly and check `validate_reply(&status, &request.binding, simulated)`. Works after both GPU bus loss and card replacement!
   - **When `--binding` is omitted (`resolve()` path)**:
     - Try `observe(session, Some(device.clone()), require_sim)` (`gpu.observations`, keeping existing `v04_wire.rs:85-89` wire sequence intact for live cards).
     - If `observe()` fails on a **sensor/DRM/frame error** (NOT `DeviceLost -32005`, `Permission -32003`, or `Protocol` mode-mismatch), fall back to lightweight `gpu.inventory` (`device: Some(device), require_sim`), validate via `query.validate_inventory_response(&inv)?`, and extract the single matching `GpuBinding` (never falling back to another BDF).
     - If `resolve()` fails because the GPU is **absent** (`Error::Remote(e)` with `e.code == -32005` / empty `devices`) on `stress status` or `stress cancel`:
       - **Recommended v0.4.1 (wire-frozen, zero schema break)**: Fail closed with an actionable `Error::Remote` / `Error::Input` message instructing the operator to pass `--binding @job.json` (from `stress start`) to retrieve preserved `device_lost` / partial counts for `run_id` without live inventory resolution — **never** fabricating a binding or falling back to GPU 0.
       - **Optional additive protocol fallback (only if binding-free post-loss `isgctl stress status --device $BDF --run-id $ID` is explicitly desired in v0.5+)**: Add a separate read-only RPC `stress.status_by_bdf` (`{ bdf: PciBdf, run_id: u64, require_sim: bool }`, never for `start`/`cancel`), matching uniquely by `run.0.id == run_id && run.0.binding.bdf == bdf` **only** when `run.is_terminal() || self.check_gpu_binding(&run.0.binding, false).is_err()` (after `require_gpu_mode(require_sim)?`), returning the original `StressStatus` (client verifies `status.binding.bdf == device && status.run_id == run_id && (!require_sim || status.simulated)`). Keeping `StressLookup.binding` mandatory in `stress.status`/`stress.cancel` avoids breaking `v04_wire.json` and `v04_regression.rs`.
4. **Optional GUI follow-up (`crates/isg-gui/src/views/gpu_stress.rs:350-367`)**: Allow `self.run.can_poll()` to emit `GpuRequest::Status(lookup)` using its retained `StressLookup` even while `!self.verified`, until a terminal `StressStatus` arrives (while keeping `Start` disabled until inventory re-verifies).

#### 3. Unit, Integration & Mutation Tests
- **`crates/isgd/src/tests/v04.rs`** (integration tests over framed Unix IPC):
  1. `stress_status_and_cancel_remain_accessible_after_gpu_replacement_and_loss`:
     - Start simulated stress job on `nv` (`expected_min_work: 65536`, `timeout_ms: 10000`); wait for `completed_work > 0` or `Ready`; inject `sim-inject replace_device` (`uuid: "SIM-NV-REPLACEMENT"`); call `worker_poll(&rpc.tx)`.
     - Assert `stress.status` with original `nv` binding returns `Ok(StressStatus)` with `termination_reason == Some(TerminationReason::DeviceLost)`, `passed() == false`, preserved `completed_work`, `binding == *nv`.
     - Assert `stress.status` and `stress.cancel` with the **replacement** binding + original `run_id` return `-32010` (`Stale`).
     - Repeat without `worker_poll` (pre-poll window): inject `replace_device`, immediately call `stress.cancel` with original `nv` binding → returns `Ok(StressStatus)` with `termination_reason == Some(TerminationReason::Cancelled)`, `passed() == false`.
     - Confirm existing `hardware_service_rechecks_require_sim_on_every_gpu_request_before_backend_access` (`tests/v04.rs:414-447`) still asserts `ErrorKind::Permission` for `stress.status` and `stress.cancel`.
  2. **Dedicated Mid-Run Client Socket Drop IPC Test** — `stress_run_completes_and_passes_after_starting_client_disconnects_mid_run`:
     - Add a `#[cfg(test)]` launcher hook on `StressRuns` (avoiding dependency on a prebuilt `target/debug/isg-compute-worker` under `cargo test -p isgd`) and `RpcWorker::admin_with_handle(&self) -> (UnixStream, JoinHandle<io::Result<()>>)`.
     - `let (mut starter, conn_task) = rpc.admin_with_handle();` → `stress.start` (`expected_min_work: 12288`) → assert `started.termination_reason.is_none() && !started.passed()`.
     - Test supervisor emits `Ready(Simulator)` + `Progress(4096, 0)` and blocks on a `oneshot::Receiver` (`release_finish`).
     - On a separate `monitor` connection, assert `stress.status` shows `completed_work == 4096`, `termination_reason == None`.
     - `drop(starter); conn_task.await.unwrap().unwrap();` — **proves the server's `ipc::connection` task received EOF and exited completely while the stress job was mid-run**.
     - Verify `stress.status` on `monitor` is still running (`termination_reason == None`, `completed_work == 4096`).
     - Signal `release_finish.send(())` → supervisor emits `Progress(12288, 0)` + `Final(Completed)` + `cleaned(true)`.
     - Poll `stress.status` on `monitor` (and inspect raw JSON frame): assert `termination_reason == Some(TerminationReason::Completed)`, `passed() == true`, raw JSON `"passed": true`, `completed_work == 12288`, `data_errors == 0`, `rig.observed()["writes"] == writes_before`.
  3. **`tests/v04_e2e.py`** — Add real-worker E2E case `disconnect_mid_run_completes`: open raw `AF_UNIX` socket, send `stress.start` (`expected_min_work: 16384`, 4 batches × 10 ms), close socket immediately before completion, poll on fresh sockets until `termination_reason == "completed"`, `passed == True`, `completed_work == 16384`, `data_errors == 0`.
- **`crates/isgctl/tests/support/v04_wire.rs`**:
  - `stress_status_with_saved_binding_bypasses_live_observation_and_checks_mode` (verifies `whoami` -> `stress.status`, simulator-mode mismatch rejected before `stress.status`, `device != binding.bdf` rejected locally).
  - `stress_lookup_falls_back_to_inventory_on_sensor_error_but_never_to_another_gpu_on_device_lost`.
- **Mutation Verification**:
  - *Mutation A1*: Re-insert `self.check_gpu_binding(&q.binding, q.require_sim)?;` at `gpu04.rs:337` → `stress_status_and_cancel_remain_accessible_after_gpu_replacement_and_loss` MUST fail with `-32010`/`-32005`; restore → passes.
  - *Mutation A2*: Remove `self.require_gpu_mode(q.require_sim)?;` at `gpu04.rs:337` → `hardware_service_rechecks_require_sim_on_every_gpu_request_before_backend_access` MUST fail (`Stale` instead of `Permission`); restore → passes.
  - *Mutation A3*: In `crates/isgd/src/ipc.rs:440`, trigger `stress.request_stop_all()` on client socket EOF → `stress_run_completes_and_passes_after_starting_client_disconnects_mid_run` MUST fail (`Cancelled`, `passed == false`); restore → passes.

---

### 4.2 Bug B: Vulkan Timestamp `WAIT_BIT`, Tail-Batch 0-Tick Poisoning & 256 KiB Cache Residency

#### 1. Root Cause, Impact & Edge Cases
- **B1 — Missing `VK_QUERY_RESULT_WAIT_BIT` (`crates/isg-compute-worker/src/vulkan.rs:278-294`)**:
  - `gpu_interval()` calls `get_query_pool_results(..., vk::QueryResultFlags::TYPE_64)` without `vk::QueryResultFlags::WAIT`, mapping `Err(vk::Result::NOT_READY) => Ok(None)` (`:292`).
  - Per Vulkan 1.1+ spec §18.2, signaling `VkFence` guarantees command execution completed, **not** host-side query availability unless `WAIT_BIT` is set. Any transient `VK_NOT_READY` returns `None` and poisons `measured` (`:447-449`) to `None`, making `measurement: null` and `vram_gib_s: null` on an otherwise passing run.
- **B2 — Per-batch 0-tick `None` poisoning (`crates/isg-compute-worker/src/vulkan.rs:323-324, 441-467`)**:
  - `timestamp_ns()` (`:324`) requires `elapsed >= 1.0` on **every individual batch**, and `vulkan.rs:447-449` (`measured.zip(duration)`) collapses the entire run's `measured` to `None` if **any** batch returns `None`.
  - `docs/HARDWARE-ACCEPTANCE.md:14` and `crates/isg-compute-worker/src/self_check.rs:16-17` both use `65,539 = 65,536 + 3` words (a 3-word / 1-workgroup tail batch).
  - **Hardware-Clock Nuance (Static Code-Path Audit)**: On discrete RTX 40/50 (`timestampPeriod = 1 ns`) and RDNA 3/4 (`~10–40 ns`), `TOP_OF_PIPE` + `ALL_COMMANDS -> COMPUTE_SHADER` barrier + dispatch + `BOTTOM_OF_PIPE` (`vulkan.rs:244-255`) typically spans hundreds of ns (`> 1` tick), so **missing `WAIT_BIT` (`NOT_READY`) or coarse/virtualized timestamp clocks** (e.g. 1 µs–10 µs counter periods) are the sharper `null` triggers, while on fine clocks the 3-word tail contributes fixed launch/barrier overhead skew rather than 0 ticks. Additionally, rounding `ticks * period` to `u64` per batch (`:323`) accumulates rounding error over multi-thousand-batch runs.
  - **Protocol constraint**: `StressStatus::validate` (`validation.rs:126`) and `RunState::finish_receipt` (`stress04.rs:382`) enforce `sample.bytes == 8 * completed_work`. Therefore a 0-tick batch must contribute `0` ticks to the accumulated run total (not be dropped from `bytes`), while the **run-level** total still requires `elapsed_ns > 0` (`vulkan.rs:460`).
- **B3 — 256 KiB Buffer Size / L2 & Infinity Cache Residency & Interconnect Latency Dominance (`vulkan.rs:20, 44`, `buffers.rs:12, 99, 117-123`)**:
  - `MAX_BATCH_WORDS = 65_536` (`256 KiB` per buffer; `512 KiB` `SOURCE + DESTINATION`) sits 100% inside RTX 40/50 L2 (48–96 MiB) and RDNA 3/4 Infinity Cache (64–96 MiB), measuring on-chip cache/dispatch overhead instead of off-chip GDDR bandwidth or real VRAM cells.
  - Synchronous 256 KiB `interconnect` submits (`queue_submit` → `wait_for_fences` → `invalidate`, `vulkan.rs:386-417`) are dominated by ~20–80 µs kernel/interrupt round-trip latency rather than PCIe 4.0/5.0 x16 link bandwidth.
  - `buffers.rs:117-123` fails with `InsufficientWork` without shrinking `capacity` if alignment pushes total allocation above `MAX_ALLOCATED` or `device.available`.
- **Critical Compatibility Edge Case (`crates/isg-compute-worker/src/self_check.rs:16-17, 76-79, 145-159`)**:
  - `--self-check-vulkan-software` and `software_readback_bit_error` hard-assert `submitted_batches == 2`, `retired_batches == 2`, and `progress == [(65_536, 0), (65_539, 0)]`. Raising `MAX_BATCH_WORDS` blindly for `Target::Software` would collapse `65,539` into 1 batch and break both tests.

#### 2. Proposed Code Fix (Phased: v0.4.1 Immediate + Post-Baseline Calibrated Sizing)

**(a) Phase 1 (v0.4.1 — zero protocol/shader/quota churn)**
1. **B1 (`crates/isg-compute-worker/src/vulkan.rs:278-294`)**: Add `vk::QueryResultFlags::WAIT` (`fence` has already signaled at `:414`, so forward progress is spec-guaranteed and still bounded by `Watchdog`'s 1 s `CLEANUP_GRACE`):
   ```rust
   match unsafe {
       self.device.handle.get_query_pool_results(
           self.queries,
           0,
           &mut ticks,
           vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
       )
   } {
       Ok(()) => Ok(timestamp_ticks(
           ticks,
           self.device.timestamp_bits,
           self.device.timestamp_period,
           host_window,
       )),
       Err(vk::Result::NOT_READY) => Ok(None), // defensive fallback
       Err(error) => Err(classify_vk(error)),
   }
   ```
2. **B2 (`crates/isg-compute-worker/src/vulkan.rs:313-325, 372, 441-467`)**: Accumulate raw ticks (`Option<u128>`) for `Vram` (allowing valid 0-tick quantized batches while still rejecting wrap ambiguity/invalid clock metadata) and convert to `elapsed_ns` **once** at run end, still requiring `elapsed_ns >= 1`:
   ```rust
   fn timestamp_ticks(ticks: [u64; 2], bits: u32, period: f32, host_window: Duration) -> Option<u64> {
       if !(1..=64).contains(&bits) || !period.is_finite() || period <= 0.0 {
           return None;
       }
       let period = f64::from(period);
       // A host bracket long enough for a full counter period cannot disambiguate wraps.
       if host_window.as_nanos() as f64 >= 2.0_f64.powi(bits as i32) * period {
           return None;
       }
       let mask = u64::MAX >> (64 - bits);
       Some(ticks[1].wrapping_sub(ticks[0]) & mask) // 0 ticks is valid for sub-period batches
   }

   fn ticks_to_ns(total_ticks: u128, period: f32) -> Option<u64> {
       if total_ticks == 0 || !period.is_finite() || period <= 0.0 {
           return None;
       }
       let elapsed = (total_ticks as f64 * f64::from(period)).round();
       (elapsed >= 1.0 && elapsed < u64::MAX as f64).then_some(elapsed as u64)
   }
   ```
   - In `execute()`:
     - Track `measured_ticks: Option<u128> = Some(0)` for `Vram`, and `measured_host_ns: Option<u64> = Some(0)` for `Interconnect` (adding `u64::try_from(host_window.as_nanos()).ok()`).
     - On `TerminationReason::Completed`:
       - `Vram`: `elapsed_ns = measured_ticks.and_then(|t| ticks_to_ns(t, state.device.timestamp_period))` (a single-batch 0-tick run still produces `None`; a 65,536 + 3-word run with `[500 ticks, 0 ticks]` produces `Some(500 * period)`; any `NOT_READY` or wrap-ambiguous batch still poisons the entire run to `None`!).
       - `Interconnect`: `elapsed_ns = measured_host_ns.filter(|ns| *ns > 0)`.
     - Preserve `bytes = plan.workload.bytes_for_work(result.completed_work)?` (`8 * completed_work`), `DeviceTimestamp` (`vram_gib_s`, $2^{30}$), and `HostRoundTrip` (`interconnect_gb_s`, $10^9$).
3. **Adaptive capacity shrink (`vulkan.rs:43-49`, `buffers.rs:82-123`)**:
   - Keep `SOFTWARE_MAX_BATCH_WORDS = 65_536` for `Target::Software` (preserving `self_check.rs` 2-batch behavior).
   - If `Buffers::new(&device, capacity)` returns `Err(TerminationReason::InsufficientWork)` (heap budget or `MAX_ALLOCATED` exceeded due to driver alignment), halve `capacity /= 2` down to `>= GROUP_SIZE` (or `>= 1`) before returning `InsufficientWork`.

**(b) Phase 2 (Post-baseline calibrated physical sizing — `Target::Physical` only, coordinated with §3 quotas)**
- Do **not** blindly bump all 4 buffers to 128 MiB (which would burn 256 MiB host RAM RSS in `UPLOAD`/`READBACK` and collide with `isg-compute@.service` `MemoryMax=`).
- Instead, decouple **staging** (`HOST_VISIBLE` `UPLOAD`/`READBACK`) from **device-local** (`DEVICE_LOCAL` `SOURCE`/`DESTINATION`) on `Target::Physical`:
  - **`UPLOAD` / `READBACK` staging**: cap at `STAGE_MAX_WORDS = 4_194_304` (16 MiB/buffer = 32 MiB total host-visible RSS, clamped by `device.available` and `MemoryHigh=` from stock `v0.4.0` baseline receipts). For `interconnect`, a 16 MiB upload + 16 MiB readback (32 MiB/batch) reduces ~50 µs submit overhead to `<4%` even on PCIe 5.0 x16 while keeping per-batch latency `<3 ms` (preserving `<=10 ms` `poll_fence` cancellation responsiveness).
  - **`SOURCE` / `DESTINATION` VRAM working set**: for `Vram` on `Target::Physical`, cap at `VRAM_MAX_BATCH_WORDS = 33_554_432` (128 MiB/buffer = **256 MiB total device-local VRAM**, exceeding 72–96 MiB L2/Infinity Cache on RTX 4090/5090 & RX 7900 XTX), clamped by `plan.expected_min_work`, `device.max_storage_range / 4` (Vulkan 1.1 guarantees `>= 128 MiB`), and `device.available[vram_heap] / 2` (which `device.rs:147-164` already bounds to `min(heap/8, free_budget - reserve)`).
  - Execution loop for `Vram` when `device_capacity > stage_capacity`: stream `SOURCE` in `stage_capacity` chunks (`fill_input` → `flush` → `cmd_copy_buffer` with `dst_offset`), run **one timestamp-bracketed `cmd_dispatch`** across the entire `count` words (`SOURCE` → `DESTINATION`), then read back `DESTINATION` in `stage_capacity` chunks and run `reference::error_count` on every single word.
  - **`stress.comp` / `stress.spv` stays 100% byte-identical**; every word is still read back and CPU-verified; `bytes == 8 * completed_work` and GiB/s vs GB/s units stay identical.
  - Add a large-working-set bandwidth verification step (e.g. `--expected-min-work 67108864` = 256 MiB = 512 MiB read+write) to `docs/HARDWARE-ACCEPTANCE.md` alongside the 65,539-word smoke test.

#### 3. Unit, Integration & Mutation Tests
- **`crates/isg-compute-worker/src/vulkan.rs`**:
  - Replace/expand `timestamp_wrap_requires_an_unambiguous_bracket` (`:498-507`):
    - `timestamp_ticks([253, 2], 8, 1.0, 12ns) == Some(5)`
    - `timestamp_ticks([253, 2], 8, 1.0, 256ns) == None` (wrap ambiguity)
    - `timestamp_ticks([42, 42], 64, 1000.0, 12ns) == Some(0)` (sub-period tail batch valid)
    - `ticks_to_ns(0, 1.0) == None` (single-batch / all-zero run STILL rejected)
    - Multi-batch accumulation: `[500 ticks, 0 ticks]` with `period = 10.416667` → `Some(5208)` (no tail poisoning, no per-batch drift); `[500 ticks, None (wrap)]` → `None`.
    - `timestamp_ticks([0, 1], 0, 1.0, 12ns) == None` and non-finite/`<= 0` `period` → `None`.
- **`crates/isg-compute-worker/src/buffers.rs`**:
  - Unit test verifying adaptive capacity shrink succeeds on a tight heap budget where initial `capacity` fails alignment/budget, while `Unsupported` (no matching memory type) still fails immediately without looping.
- **`crates/isg-compute-worker/src/self_check.rs`**:
  - Verify `--self-check-vulkan-software` continues passing `submitted_batches == 2`, `retired_batches == 2`, `progress == [(65_536, 0), (65_539, 0)]`, AND (on Lavapipe where `timestamp_bits > 0`) `vram_gib_s.is_some()` and `interconnect_gb_s.is_some()`.
- **Mutation Verification**:
  - *Mutation B1*: Remove `vk::QueryResultFlags::WAIT` from `vulkan.rs:283` → static/unit check (extract flag constant `const QUERY_FLAGS: vk::QueryResultFlags = vk::QueryResultFlags::TYPE_64.union(vk::QueryResultFlags::WAIT);` asserted by unit test) MUST fail; restore → passes.
  - *Mutation B2*: Reject `delta == 0` inside `timestamp_ticks` → multi-batch `[500, 0]` unit test MUST fail; accept `total_ticks == 0` in `ticks_to_ns` → single-batch `[0]` unit test MUST fail; restore → passes.
  - *Mutation B3*: Apply physical batch cap to `Target::Software` → `--self-check-vulkan-software` (`submitted_batches == 2`) MUST fail; restore → passes.

---

### 4.3 Risk C: `EXIT_GRACE = 500 ms` Post-`Final` Process Exit, Cgroup Drain & D-Bus Reaping Race

#### 1. Root Cause, Impact & Edge Cases (Verified Scope Boundary)
- **What does NOT run under `EXIT_GRACE` (verified by code-path audit)**:
  - In `crates/isg-compute-worker/src/transport.rs:199-204`, `Engine::Hardware(vulkan) => vulkan.execute(...)` moves `Vulkan` **by value** into `Vulkan::execute(mut self, ...)` (`vulkan.rs:360-361`) **before** `finish()` (`transport.rs:204,115-125`) writes `WorkerEvent::Final`.
  - On clean completion (`state.pending == false`, `vulkan.rs:414,454`), `Vulkan::drop` (`:472-479`) runs `Resources::drop` → `Buffers::drop` → `Device::drop` (`vkDestroyDevice`) → `LoadedInstance::drop` (`vkDestroyInstance`) → `ash::Entry` (`dlclose`) **before `Final` is emitted**. Slow Vulkan handle destruction therefore consumes `plan.timeout_ms` (`stress04.rs:207-209`), **not** `EXIT_GRACE`.
- **What DOES run under `EXIT_GRACE = 500 ms` (`stress_transport04.rs:21,232,293-309` & `stress_physical04.rs:26,320-365`) — CONFIRMED**:
  1. **Tight 500 ms post-`Final` budget**: After `read_events` receives `Final(Completed)`, `exchange()` returns `Instant::now() + EXIT_GRACE` (`500 ms`, `stress_transport04.rs:232`). That single 500 ms covers: worker `stream.shutdown(Shutdown::Both)` (`transport.rs:324`), waking detached `worker-control` (`transport.rs:53`) & `worker-watchdog` (`watchdog.rs:20,40-44`) threads, libc `exit(0)` (including `atexit`/`.fini_array` of any `RTLD_NODELETE`-pinned ICD shared libraries and driver background thread teardown), kernel cgroup drain (`populated 0`), systemd `SIGCHLD` → `ActiveState == inactive`, and 4 sequential D-Bus `Properties.Get` RPCs (`ActiveState`, `ExecMainCode`, `ExecMainStatus`, `Result`) inside `BUS_WAIT = 500 ms` (`stress_physical04.rs:26,324-336`).
  2. **False-failure escalation (`stress_transport04.rs:293-309`, `stress_physical04.rs:345-365`)**: If `scope.exit_by(until)` returns `None` at 500 ms, `reap()` calls `scope.terminate()` (`StopUnit("replace")` + `pidfd_send_signal(SIGKILL)`), killing a cleanly-exiting worker and flipping a valid `Final(Completed)` into `TerminationReason::WorkerExit` (`passed: false`, `stress04.rs:307-313`).
  3. **Zero-retry D-Bus failure (`stress_physical04.rs:337-340`)**: Once `self.group.populated()? == false`, **any single** transient D-Bus timeout/error in those 4 sequential `Get` calls immediately returns `Ok(Some(false))` without retrying within `until`, immediately committing `run.cleaned(false)` → `WorkerExit` (`passed: false`).
- **Edge cases**:
  - `WorkerRun::state()` (`stress04.rs:207-209`) enforces `plan.timeout_ms` continuously until `state.cleaned == true` (`stress04.rs:675-680`). Widening clean post-`Final` exit grace therefore **cannot** bypass `plan.timeout_ms`.
  - `StressRuns::stop_all()` (`stress04.rs:12,142-166`) uses `SHUTDOWN_WAIT = 5s`. Cancellation/abort exit grace MUST remain bounded well inside `5s`.
  - Fail-closed invariant: if the cgroup is empty (`populated == false`) and exit evidence (`CLD_EXITED`, status `0`, `Result == "success"`) STILL cannot be confirmed by the end of the grace window, `reap()` MUST still resolve to `cleaned(false)` → `WorkerExit` (never `Completed`).

#### 2. Proposed Code Fix

**(a) `crates/isgd/src/stress_transport04.rs:20-23, 216-249, 257-310`** — Separate clean vs cancel grace & retry transient D-Bus errors until `until`:
```rust
const POLL: Duration = Duration::from_millis(10);
const WRITE_WAIT: Duration = Duration::from_millis(200);
const CLEAN_EXIT_GRACE: Duration = Duration::from_millis(2_000);
const CANCEL_GRACE: Duration = Duration::from_millis(500);
const CANCEL_EXIT_GRACE: Duration = Duration::from_millis(1_000);
const KILL_RETRY: Duration = Duration::from_secs(1);
```
- In `exchange()`:
  - Clean `Ok(())` after `Final`: return `Instant::now() + CLEAN_EXIT_GRACE` (`2_000 ms`; total job wall-time still bounded by `plan.timeout_ms` via `WorkerRun::state()`).
  - Pre-start stop / `Start` write error: return `Instant::now() + CANCEL_EXIT_GRACE`.
  - Active `Cancel` / error: wait up to `CANCEL_GRACE` (`500 ms`) for cooperative `Final`, then return `Instant::now() + CANCEL_EXIT_GRACE` (`1_000 ms`, giving `500 ms + 1_000 ms + 1_000 ms KILL_RETRY = 2.5 s < 5 s SHUTDOWN_WAIT`).
- In `Scope::exit_by(&mut self, until: Instant)`:
  - Call `scope.try_exit(remaining_bus_wait).await` returning `io::Result<ExitProbe>`:
    - `ExitProbe::Running` (cgroup populated or `ActiveState` still `active`/`deactivating`) → sleep `POLL` until `until`.
    - `ExitProbe::Exited(bool)` (cgroup empty AND definitive `inactive`/`failed` properties read) → return `Some(ok)`.
    - `ExitProbe::TransientBusError` (cgroup empty, D-Bus call timed out/busy) → retry with `POLL` while `Instant::now() < until`; once `Instant::now() >= until`, return **`Some(false)`** (fail-closed `WorkerExit` without needless `SIGKILL` on an already-empty cgroup!).

**(b) `crates/isgd/src/stress_physical04.rs:26, 320-342`** — Cut 4 sequential D-Bus `Properties.Get` RPCs to 2 (`ActiveState` on `self.unit` + `org.freedesktop.DBus.Properties.GetAll(SERVICE)` via a `Properties` proxy pinned to `owner` + `object`) and distinguish transient D-Bus errors:
- **Critical `zbus` interface dispatch requirement**: `self.service` (`stress_physical04.rs:285`) is a `zbus::Proxy` bound to interface `org.freedesktop.systemd1.Service`. In `zbus 5.x`, `Proxy::call("GetAll", ...)` dispatches on the proxy's bound interface (`org.freedesktop.systemd1.Service.GetAll`, which does not exist and fails with `org.freedesktop.DBus.Error.UnknownMethod`), **not** `org.freedesktop.DBus.Properties.GetAll`. Construct a dedicated `self.props` proxy bound to `"org.freedesktop.DBus.Properties"` pinned to the verified `OwnedUniqueName` (`owner`) and unit `object` path (via `systemd_proxy(&conn, &owner, object.clone(), "org.freedesktop.DBus.Properties")` from §5.2, or equivalently `zbus::fdo::PropertiesProxy` pinned to `owner` + `object`, or `self.service.connection().call_method(Some(&self.owner), self.service.path(), Some("org.freedesktop.DBus.Properties"), "GetAll", &(SERVICE,))`).
```rust
const BUS_WAIT: Duration = Duration::from_millis(1_000);
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

pub(crate) enum ExitProbe {
    Running,
    Exited(bool),
    TransientBusError,
}

impl PhysicalScope {
    pub(crate) async fn try_exit(&self, budget: Duration) -> io::Result<ExitProbe> {
        if self.group.populated()? {
            return Ok(ExitProbe::Running);
        }
        let wait = budget.min(BUS_WAIT).max(Duration::from_millis(50));
        let query = timeout(wait, async {
            let state: String = self.unit.get_property("ActiveState").await?;
            if !matches!(state.as_str(), "inactive" | "failed") {
                return Ok::<_, zbus::Error>(ExitProbe::Running);
            }
            // `self.props` is a `zbus::Proxy<'static>` bound to `PROPERTIES`
            // ("org.freedesktop.DBus.Properties") and pinned to `owner` + `object`
            // (or equivalently `zbus::fdo::PropertiesProxy` pinned to `owner` + `object`).
            let props: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
                self.props.call("GetAll", &(SERVICE,)).await?;
            let ok = parse_service_exit_ok(&props);
            Ok(ExitProbe::Exited(ok))
        })
        .await;
        match query {
            Ok(Ok(probe)) => Ok(probe),
            // Retry within grace window; caller fails closed (false) once grace expires.
            _ => Ok(ExitProbe::TransientBusError),
        }
    }
}
```
Where pure helper `parse_service_exit_ok(props)` extracts `ExecMainCode: i32`, `ExecMainStatus: i32`, and `Result: &str`, returning `true` **iff** all three are present with exact types and `code == libc::CLD_EXITED && status == 0 && result == "success"` (otherwise `false` — fail-closed on any missing/unexpected property!).

**(c) `crates/isg-compute-worker/src/transport.rs:207-222, 322-325` & `watchdog.rs:14-44`** — Deterministic clean thread drain before `exit(0)`:
- Store `Option<std::thread::JoinHandle<()>>` in `Watchdog` and join it in `Watchdog::drop` after `send(Notice::Finished)` (sub-ms exit, zero blocking).
- Call `stream.shutdown(Shutdown::Both)` immediately after `run_job()` (before `Watchdog` drop) so `worker-control` observes EOF and terminates cleanly before libc `exit(0)` runs `.fini_array` destructors.

#### 3. Unit, Integration & Mutation Tests
- **`crates/isgd/src/stress_transport04.rs`**:
  - `clean_final_tolerates_post_final_exit_above_500ms_within_clean_grace`: child fixture emits `Ready` + `Final(Completed)` and sleeps `700 ms` before `exit(0)` → `reap()` confirms `cleaned(true)` (`Completed`, `passed == true`) without sending `SIGKILL`.
  - `hung_post_final_exit_past_clean_grace_escalates_and_fails_closed`: child fixture emits `Final(Completed)` and blocks forever → `reap()` escalates after `CLEAN_EXIT_GRACE`, kills child, and records `WorkerExit` (`passed == false`).
  - `transient_dbus_error_retries_within_grace_and_fails_closed_at_expiry`: pure state-machine test driving `exit_by_probe` with: (a) `[TransientBusError, Exited(true)]` before `until` → `Some(true)`; (b) `[TransientBusError, ...]` past `until` → `Some(false)` (never hangs, never returns `Some(true)`).
- **`crates/isgd/src/stress_physical04.rs`**:
  - `parse_service_exit_ok_requires_exact_cldexited_zero_and_success` (tests missing keys, wrong types, `CLD_KILLED`, nonzero status, `Result != "success"` → all `false`; exact triple → `true`).
  - Existing `packaged_scope_confirms_clean_exit_without_dispatching_gpu_work` (`:420-437`, wired into VM/rehearsal suite per Section 5).
- **Mutation Verification**:
  - *Mutation C1*: Lower `CLEAN_EXIT_GRACE` back to `500 ms` → `clean_final_tolerates_post_final_exit_above_500ms_within_clean_grace` MUST fail (`WorkerExit`); restore → passes.
  - *Mutation C2*: Map `TransientBusError` immediately to `Some(false)` (old `:340` behavior) → `transient_dbus_error_retries_within_grace_and_fails_closed_at_expiry` case (a) MUST fail; map `TransientBusError` at expiry to `Some(true)` → case (b) MUST fail; restore → passes.
  - *Mutation C3*: Drop the `Result == "success"` check in `parse_service_exit_ok` → `parse_service_exit_ok_requires_exact_cldexited_zero_and_success` MUST fail; restore → passes.

---

### 4.4 Gap D: `StressStatus::validate` Accepting Invalid `measurement` When Rate Fields Are `None`

#### 1. Root Cause, Impact & Edge Cases
- **Confirmed Defect (`crates/isg-protocol/src/v04/validation.rs:117-146`)**:
  - When `self.measurement` is `Some(sample)` on a Vulkan backend with `sample.bytes == 8 * completed_work`, line `131` computes `let rate = sample.rate(self.workload);`.
  - `BandwidthSample::rate` (`validation.rs:63-75`) returns `None` when `sample.elapsed_ns == 0` **or** when `(workload, sample.time_basis)` mismatches (`(Vram, HostRoundTrip)` or `(Interconnect, DeviceTimestamp)`).
  - If **both** `self.vram_gib_s` and `self.interconnect_gb_s` are `None`, then `rates_match(None, None)` (`:152`) returns `true`, and `StressStatus::validate()` erroneously returns `Ok(())` for an invalid `BandwidthSample`!
  - Additionally, if `completed_work == 0` with `measurement: Some(BandwidthSample { bytes: 0, elapsed_ns: 1000, time_basis: matching })` and `vram_gib_s: Some(0.0)`, `validate()` currently accepts a bogus 0-work measurement (whereas `stress04.rs:378` refuses `work == 0`).
  - *Why existing tests missed it*: `crates/isg-protocol/tests/v04_regression.rs:199-230` mutated `/measurement/elapsed_ns` or `/measurement/time_basis` on `vram_completed` / `interconnect_completed` while leaving `vram_gib_s` / `interconnect_gb_s` **non-null**, hitting `rates_match(Some(_), None) == false` instead of `rates_match(None, None) == true`.
  - *Impact*: Although `isgd` (`stress04.rs:378-394`) and `isg-compute-worker` (`vulkan.rs:455-466`) never emit this malformed shape, any untrusted/corrupted wire payload or third-party client deserializing `StressStatus` passes `Deserialize` (`validation.rs:217`) and reaches `isg-gui` (`gpu_stress.rs:674` displays `measurement` bytes/ns alongside `"-"` rate!).
- **Critical Edge Cases & Code-Contract Non-Regression Boundaries**:
  1. **MUST NOT require `termination_reason == Some(Completed)`**: Between `RunState::finish_receipt` (`stress04.rs:374-394`) and `WorkerRun::cleaned(true)` (`:307-313`), a legitimate `StressStatus` has `termination_reason: None`, `completed_work > 0`, `measurement: Some(sample)`, and matching `vram_gib_s`/`interconnect_gb_s` (also explicitly unit-tested in `crates/isg-gui/src/views/gpu_stress_run.rs:883-900`).
  2. **DO NOT modify `GpuObservation::validate` (`crates/isg-protocol/src/v04/mod.rs:88-96`)**: By intentional `v0.4.0` protocol contract, allowing `status != SampleStatus::Ok` with `value: Some(v)` is last-reported-value behavior documented in `docs/V04-GPU-COMPUTE-SPEC.md:37` and tested in `crates/isg-gui/src/views/gpu_observations.rs:86-92,246-255` (`"Last reported 0 W"` + `"Timeout"`). Tightening it would break GUI rendering and fail `gpu.observations` (`gpu04.rs:289`) after `SimFault::Stale`.
  3. **DO NOT modify `isg-sim` `Source` retention (`crates/isg-sim/src/sensors.rs:38-86`, `machine.rs:865`)**: By intentional `v0.4.0` simulator contract, retaining `(value, at, seq)` on stale/failed simulated reads is deliberate `SourceSample` caching required by `sensors.rs:731-734` and `Psu::frame` (`:651-661`); all consumers gate on `status == SampleStatus::Ok`, never-read sensors stay `None`, physical backends emit `None`, and `0` is never synthesized.

#### 2. Proposed Code Fix (`crates/isg-protocol/src/v04/validation.rs:117-135`)
```rust
        let rate = if let Some(sample) = &self.measurement {
            if !matches!(
                self.backend,
                Some(ComputeBackend::VulkanHardware | ComputeBackend::VulkanSoftware)
            ) {
                return Err(IsgError::invalid(
                    "bandwidth measurement requires a Vulkan backend",
                ));
            }
            if self.completed_work == 0 || sample.bytes == 0 {
                return Err(IsgError::invalid(
                    "bandwidth measurement requires compared work",
                ));
            }
            if self.workload.bytes_for_work(self.completed_work) != Some(sample.bytes) {
                return Err(IsgError::invalid(
                    "bandwidth bytes disagree with compared work",
                ));
            }
            let rate = sample
                .rate(self.workload)
                .filter(|value| value.is_finite() && *value > 0.0)
                .ok_or_else(|| {
                    IsgError::invalid(
                        "bandwidth measurement requires positive duration and matching time basis",
                    )
                })?;
            Some(rate)
        } else {
            None
        };
```
Properties guaranteed:
- Every `Some(measurement)` MUST yield a positive finite rate with matching `time_basis`, nonzero `elapsed_ns`, nonzero `completed_work` (`bytes == 8 * completed_work`), Vulkan backend, AND matching `vram_gib_s` (for `Vram`) or `interconnect_gb_s` (for `Interconnect`) while the opposite rate field is `None`.
- Both `Serialize` (`validation.rs:163`) and `Deserialize` (`validation.rs:217`) invoke `validate()`, rejecting malformed samples on both ends.
- Zero regression to `v04_wire.json`, `v04_golden.rs`, `gpu_stress_run.rs:883-900`, `stress04.rs:604-650`, or `GpuObservation::validate`.

#### 3. Unit, Regression & Mutation Tests
- **`crates/isg-protocol/tests/v04_regression.rs`**:
  1. `status_rejects_invalid_measurement_even_when_both_rate_fields_are_null`:
     - Starting from `vram_completed` with `vram_gib_s = null, interconnect_gb_s = null`:
       - `measurement.elapsed_ns = 0` → `serde_json::from_value::<StressStatus>` MUST fail (`Err`), and direct `status.validate()` MUST return `ErrorKind::Invalid`.
       - `measurement.time_basis = "host_round_trip"` → MUST fail both `Deserialize` and `validate()`.
     - Starting from `interconnect_completed` with `vram_gib_s = null, interconnect_gb_s = null`:
       - `measurement.elapsed_ns = 0` → MUST fail.
       - `measurement.time_basis = "device_timestamp"` → MUST fail.
     - Zero-work measurement: `completed_work = 0, termination_reason = null, passed = false, measurement = {bytes: 0, elapsed_ns: 1000, time_basis: "device_timestamp"}, vram_gib_s = 0.0` (and `null`) → MUST fail.
     - Positive control: `vram_completed` with `termination_reason = null, passed = false` (preserving `received_final && !cleaned` window, valid `measurement` + matching `vram_gib_s`) → MUST pass.
  2. `observation_validate_preserves_last_reported_value_on_non_ok_status` (explicit non-regression guard):
     - Construct `GpuObservation` with `SampleStatus::Timeout`, `value: Some(0.0)`, `collected_at_mono_ns: Some(50)`, `time_basis: TimeBasis::SourceSample` → `validate()` MUST return `Ok(())` (preventing accidental D1 tightening).
- **Mutation Verification**:
  - *Mutation D1*: Revert `sample.rate(self.workload)...ok_or_else(...)?` back to bare `sample.rate(self.workload)` → `status_rejects_invalid_measurement_even_when_both_rate_fields_are_null` MUST fail on `elapsed_ns = 0` and mismatched `time_basis` with null rates; restore → passes.
  - *Mutation D2*: Remove `if self.completed_work == 0 || sample.bytes == 0` guard → zero-work measurement sub-case MUST fail; restore → passes.
  - *Mutation D3*: Add `if reading.status != SampleStatus::Ok && reading.value.is_some() { return Err(...); }` to `GpuObservation::validate` → `observation_validate_preserves_last_reported_value_on_non_ok_status` AND `crates/isg-gui/src/views/gpu_observations.rs:246` MUST fail; restore → passes.

---

### 4.5 Cross-Bug Implementation Order & Verification Matrix

| Priority / Stage | Item | Target Crates | Gate / Dependency |
| --- | --- | --- | --- |
| **Stage 1 (v0.4.1 immediate)** | Gap D (`StressStatus::validate`) | `isg-protocol` | Pure protocol + regression tests; zero runtime deps |
| **Stage 1 (v0.4.1 immediate)** | Bug A (`gpu04.rs`, `isgctl`, IPC drop test) | `isgd`, `isgctl`, `tests/v04_e2e.py` | Preserves `v04.rs:414-447` & `v04_wire.rs`; optional GUI poll polish |
| **Stage 1 (v0.4.1 immediate)** | Bug B Phase 1 (`WAIT_BIT`, tick accumulation, adaptive shrink) | `isg-compute-worker` | Preserves `self_check.rs` 2-batch software contract |
| **Stage 1 (v0.4.1 immediate)** | Risk C (`CLEAN_EXIT_GRACE`, `org.freedesktop.DBus.Properties.GetAll`, transient D-Bus retry, worker thread drain) | `isgd`, `isg-compute-worker` | Aligns with §1 (`RefUnit`/SELinux), §5.2 (`owner`-pinned `Properties` proxy), & `SHUTDOWN_WAIT = 5s` |
| **Stage 3 (Baseline-evidence-gated)** | Bug B Phase 2 (decoupled 16 MiB staging + up to 128 MiB `DEVICE_LOCAL` VRAM working set on `Target::Physical`) | `isg-compute-worker`, `docs/HARDWARE-ACCEPTANCE.md` | Calibrated against stock `v0.4.0` physical RTX 40/50 & RDNA 3/4 RSS/heap baseline receipts (§3 quotas) |

---

## 5. AMD 实机验收自动化、安全/打包一致性与测试盲区整改设计

本节针对 `v0.4.0`（`d1ff6b9`）在原版 `v0.4.0` 实卡基线采证之后需同步收敛的 5 项工程缺口给出可直接落地的代码、打包脚本、CI 接线与变异验证（break → fail → restore → pass）方案。所有改动均保持 `v0.4.0` 核心契约红线（见 [v0.4 GPU Compute Spec](V04-GPU-COMPUTE-SPEC.md)、[Compute Worker](V04-COMPUTE-WORKER.md)、[v0.4 Packaging](V04-PACKAGING.md) 与 [v0.4.0 Handoff & Cleanroom Audit](audits/10-v04-handoff-and-cleanroom-audit.md)：禁止回退到 GPU 0、严格区分显存 `GiB/s` 与互联 `GB/s`、严格 `passed` 判据、不可用读数保持 `null`、洁净室与公开回执零隐私泄漏）。

---

### 5.1 AMD 实机验收 CLI（`isgctl accept --hardware` 厂商感知与只读/压测分级模式）

#### 根因与现状缺陷
1. **后端模式硬编码为 NVML**：`crates/isgctl/src/accept.rs:209-214` 的 `mode_matches()` 仅接受 `(AcceptanceMode::Hardware, "nvml")` 与 `(AcceptanceMode::Sim, "sim")`，对应 `crates/isgd/src/service.rs:317-323` 的旧式 `mode()`。
2. **强依赖 legacy `probe-caps` 与非空 UUID**：`accept.rs:227-293` 仅调用 `probe-caps`（读 `Service::caps`，仅由 NVML `RealGpu::open()` 或 `VirtualClient` 填充，`service.rs:119-151,215-253`）并要求 `cap.identity.uuid` 非空（`accept.rs:264-270`）。纯 AMD 主机缺少 `libnvidia-ml.so.1` 时，`isgd` 仍可正常提供 `gpu.inventory` / `gpu.observations` / `amd.tuning.read` / `stress.*`（`ipc.rs:165-170`, `gpu04.rs:99-104,231-270`），但 `probe-caps` 直接返回 `-32001`（`backend_unavailable`）；混插 NVIDIA + AMD 主机指定 AMD BDF 时也会报 `selected_device_missing`；且物理 AMD 卡按契约返回 `uuid: null`（`crates/isg-amdgpu/src/sysfs.rs:263`）。
3. **步骤列表与物理 AMD 写入语义冲突**：`accept.rs:22-29` 固定为 NVIDIA 6 步可逆写入流程，而物理 AMD `amd.tuning.write` 按安全边界无条件返回 `-32004`（`Unsupported`，`gpu04.rs:360-371`）。

#### 整改设计
1. **保持 `service.rs` 与 NVIDIA 6 步流程 100% 向后兼容**：
   - `crates/isgd/src/service.rs:317-323` 的 `mode()` 保持 `"sim" | "nvml"`，不破坏 v0.1–v0.3 旧客户端及现有 `probe-caps`/`status` 契约。
   - NVIDIA 单卡/选卡与默认 `isgctl accept --sim`（自动选中 `0000:21:00.0`）继续执行原有 6 步、`AcceptanceReport`（`version: 1`）字段、固定原因码与退出码逻辑，零回归。
2. **CLI 参数扩展（`crates/isgctl/src/v03.rs:19-50`、`crates/isgctl/src/accept.rs:16-20`）**：
   - 在 `AcceptArgs` 新增可选只读开关与压测工作量覆盖（均默认关闭/安全值，不改变既有调用）：
     - `--readonly`（`bool`, 默认 `false`）：显式执行纯只读 v0.4 验收（适用于 monitor 账号或未获压测授权的只读基线阶段（Phase A1）；跳过 `stress.*` 与可逆写入，仅验连接、清单绑定、观测、只读调校与写拒绝）。
     - `--stress-work <N>`（`u64`, `1..=MAX_EXPECTED_WORK`, 默认 `65_539`，跨满批 `65_536` + 3-word 尾批；与 `--readonly` 互斥）。
   - `AcceptanceReport`（`crates/isg-protocol/src/v03.rs:235-241`）保持现有字段不变，仅在 v0.4 路径新增可选 `#[serde(default, skip_serializing_if = "Option::is_none")] pub profile: Option<AcceptanceProfile>`（`NvidiaV03` 序列化时省略以保 100% 向后兼容；AMD/只读路径输出 `"amd_v04"` 或 `"v04_readonly"`），并将无调校试用场景的 `reversible_trial_secs` 设为 `0`。继续严格遵守 `accept.rs:31` 脱敏约束：报告中**严禁**出现 BDF、UUID、主机名、路径或原始驱动报文。
3. **厂商感知自动分发（`accept.rs::verify()`）**：
   - **Step 0 (`connection`)**：沿用 `whoami`，校验 `sim_mode == (mode == Sim)` 与 `can_write == (effective_role == Administrator)`。
   - **预分发设备解析**：优先调用轻量 `gpu.inventory`（`GpuQuery { device: opts.device.clone(), require_sim: mode == Sim }`，响应 `readings: []`，避免大清单触及 64 KiB 帧上限，且不触发 NVML）：
     - 若对端为旧版 v0.3 守护进程返回 `-32601`（MethodNotFound），自动回落至现有 `probe-caps` NVIDIA 6 步流程。
     - 校验 `inventory.simulated == (mode == Sim)` 与 BDF 唯一性（重复 BDF → `ambiguous_device_identity`）。
     - 目标选择（严禁回退 GPU 0）：
       - 指定 `--device <BDF>`：未找到 → `selected_device_missing`；找到后按 `binding.vendor` 分发至 NVIDIA 6 步流程或 AMD v0.4 流程（若 `--readonly` 则统一走只读 v0.4 流程）。
       - 未指定 `--device`：`Sim` 模式保留自动选中 `0000:21:00.0`（NVIDIA）；`Hardware` 模式若 `devices.is_empty()` → `unsupported("no_device")`，若 `devices.len() > 1` → `failed("device_selection_required")`（即使混插 1 张 NV + 1 张 AMD 也必须显式指定 `--device`），仅当 `devices.len() == 1` 时按该卡 `vendor` 分发。
4. **AMD 实机 v0.4 验收流水线（零 NVML、零 legacy UUID RPC）**：

| 序号 | `step` | 调用 RPC 与校验条件 | 成功 `reason` | 失败/不支持映射 |
|---|---|---|---|---|
| 0 | `connection` | `whoami` 模式与角色自洽 | `mode_verified` | `mode_mismatch` / `inconsistent_role` |
| 1 | `gpu_inventory` | `gpu.inventory`：`simulated == false`、`vendor == Amd`、`generation > 0`、`provider == "amdgpu-sysfs"`、目标唯一绑定 | `device_binding_verified` | `no_device` / `device_selection_required` / `ambiguous_device_identity` |
| 2 | `gpu_observations` | `gpu.observations(device=Some(bdf), require_sim=false)`：`validate_response()` 通过，绑定（含 `generation`）一致，`readings` 非空，至少 1 条 `SampleStatus::Ok` 且 `time_basis == DirectRead`、`ttl_ns > 0`、数值有限（`drm-sysfs` 附加读数允许共存，不可用项保持 `null`） | `telemetry_observed` | `telemetry_unavailable` / `device_identity_changed` |
| 3 | `amd_tuning_read` | `amd.tuning.read(binding, require_sim=false)`：若成功，验 `simulated == false`、`binding` 一致及 `tuning.validate()`；若驱动未开 `ppfeaturemask` 或无 5 点风扇表返回 `-32004`，记为 **`Unsupported("amd_tuning_read_unsupported")`** 且**不短路后续独立步骤 4–6**（保证无 OverDrive 主机一次采集完整证据，同时因非全 `Passed` 保持 `report.passed == false`，杜绝虚假通过） | `tuning_read_verified` | `Unsupported("amd_tuning_read_unsupported")` / `Failed("device_identity_changed" \| ...)` |
| 4 | `amd_write_rejection` | 构造**语法完全合法**的 `AmdTuningWrite`（复用步骤 3 读回的 `tuning`，若步骤 3 不支持则用合法常量 5 点单调曲线 `[(30,20),(45,35),(60,55),(75,75),(85,90)]`, `core=500..1500 MHz`, `offset=0 mV`，避免触发 `-32602` 假阳性）：① `can_write == true` 时必须收到 **`-32004` (`Unsupported`)**；② `--readonly` 且 `!can_write` 时必须收到 **`-32003` (`Permission`)**（`ipc.rs:448-458`）；③ 收到 `Ok(_)` 立即判 `Failed("unexpected_physical_write_accepted")`。随后复查 `gpu.observations`（及步骤 3 成功时的 `amd.tuning.read`）确认 `generation` 与状态未变 | `physical_write_rejected`（或只读监控角色 `monitor_write_denied`） | `unexpected_physical_write_accepted` / `unexpected_write_rejection_code` / `permission_denied` |
| 5 | `stress_vram`（`--readonly` 省略） | 需 `can_write == true`。`stress.start(Vram, expected_min_work=stress_work, timeout_ms=30_000, seed=17, require_sim=false)`，轮询 `stress.status` 至终态（超时宽限 `timeout_ms + 5s`）。严查：`status.validate()`、`simulated == false`、`backend == Some(VulkanHardware)`、`termination_reason == Some(Completed)`、`data_errors == 0`、`completed_work >= expected_min_work`、`passed() == true`、`interconnect_gb_s.is_none()`、`vram_gib_s` 若有值须有限正数且与 `measurement.rate(Vram)` 一致；完后复核 `gpu.observations` `generation` 不变 | `vram_workload_verified` | `permission_denied` / `Unsupported("compute_backend_unsupported")` / `stress_data_mismatch` / `stress_timed_out` / `compute_worker_exit` / `device_lost` |
| 6 | `stress_interconnect`（`--readonly` 省略） | 同上执行 `StressWorkload::Interconnect`，严查 `vram_gib_s.is_none()`、`interconnect_gb_s`（10⁹ GB/s）与 `measurement.rate(Interconnect)` 一致、`passed() == true` 及结束后绑定未变 | `interconnect_workload_verified` | 同上 |

- 同步更新 `docs/HARDWARE-ACCEPTANCE.md`，增补 AMD 实机只读/压测验收命令、步骤原因码表与 `ppfeaturemask` 未解锁时的 `amd_tuning_read_unsupported` 签收口径。

#### 变异测试（`crates/isgctl/src/accept/tests.rs` & `tests/v04_e2e.py`）
1. **无 NVML 纯 AMD 夹具**：mock 守护进程对 `probe-caps` 返回 `-32001`，对 `gpu.inventory` 返回单张物理 AMD 卡（`uuid: null`）→ 验证 `accept --hardware` 全 7 步通过；将代码回退为调用 `probe-caps` → 测试必败，恢复后通过。
2. **写拒绝真阳性**：① mock 对物理 `amd.tuning.write` 返回 `Ok` → 步骤 4 必报 `unexpected_physical_write_accepted` 且 `passed == false`；② 故意发送非法 `core_min > core_max` 触发 `-32602` → 步骤 4 必报 `unexpected_write_rejection_code`（防止参数错误伪装成写拒绝通过）。
3. **压测与单位红线**：mock 返回 `backend: Simulator`（硬件模式）、`data_errors: 1`、`completed_work < expected_min_work` 或在 `Vram` 负载填充 `interconnect_gb_s` → 步骤 5/6 必败；恢复后通过。
4. **混插多卡禁回退**：mock 返回 1 NV + 1 AMD 且未传 `--device` → 必报 `device_selection_required`；显式传 AMD BDF → 走 AMD v0.4 路径；显式传 NV BDF → 原 6 步 NVIDIA 路径与既有单测全部保持不变。

---

### 5.2 D-Bus 与 `/run/isg-compute` 安全校验对齐（`crates/isgd/src/stress_physical04.rs`）

#### 根因与现状缺陷
1. **`/run/isg-compute` 权限与属组过宽（`stress_physical04.rs:32-46`）**：
   - 当前仅校验 `!parent.is_dir() || parent.uid() != 0 || parent.mode() & 0o022 != 0`，遗漏了 `parent.gid() != 0` 且允许 `0o755`/`0o750`/`0o711` 及特殊位（`suid`/`sgid`/`sticky`），与 `packaging/systemd/isg-compute.socket:8-11`（`DirectoryMode=0700`, `SocketUser=root`, `SocketGroup=root`, `SocketMode=0600`）、`scripts/test-installed-compute.py:135-138` 和 `packaging/selinux/check-compute-policy.py:114-121` 不一致。
2. **系统总线缺少 `SO_PEERCRED` 与唯一名钉死（`stress_physical04.rs:231-244, 270-285`）**：
   - `scoped_connection()` 直接使用 `Builder::address("unix:path=/run/dbus/system_bus_socket")` 且 `proxy()` 以可变公知名 `.destination("org.freedesktop.systemd1")` 通信，未按 `crates/isgd/src/plugins/manager.rs:208-238` 对系统总线连接执行内核 `SO_PEERCRED` 校验与 `OwnedUniqueName` 绑定。

#### 整改设计
1. **严格校验 `/run/isg-compute` 与 `worker.sock`（可单测解耦）**：
   - 将 `authenticated_path()` 拆为可参数化纯函数 `authenticated_paths(parent_path: &Path, socket_path: &Path, expected_uid: u32, expected_gid: u32) -> io::Result<()>`：
     ```rust
     fn authenticated_paths(
         parent_path: &Path,
         socket_path: &Path,
         expected_uid: u32,
         expected_gid: u32,
     ) -> io::Result<()> {
         let parent = fs::symlink_metadata(parent_path)?;
         let socket = fs::symlink_metadata(socket_path)?;
         if !parent.is_dir()
             || parent.uid() != expected_uid
             || parent.gid() != expected_gid
             || parent.mode() & 0o7777 != 0o700
             || !socket.file_type().is_socket()
             || socket.uid() != expected_uid
             || socket.gid() != expected_gid
             || socket.mode() & 0o7777 != 0o600
         {
             return Err(denied("untrusted packaged compute socket or directory"));
         }
         Ok(())
     }
     ```
   - 生产入口 `authenticated_path()` 先确认 `/run` 为非符号链接的 root 目录且 `mode & 0o022 == 0`，再调用 `authenticated_paths(Path::new("/run/isg-compute"), Path::new(SOCKET), 0, 0)`。
   - **顺带加固**：`scoped_connection()` (`stress_physical04.rs:262-266`) 已有 `User::from_name("isg-compute")`，同时取出 `gid = u.gid.as_raw()`（校验 `gid != 0`），并在 `hello()` (`L103`) 校验 `c.uid() == uid && c.gid() == gid`，与 `test-installed-compute.py:64` 完全一致。
2. **抽取共享系统总线认证模块并与 `plugins/manager.rs:208-238` 严格对齐**：
   - 抽取 `crates/isgd/src/systemd_bus.rs`（由 `plugins/manager.rs` 与 `stress_physical04.rs` 共同调用，消除双实现漂移）：
     ```rust
     pub(crate) async fn connect_systemd_at(
         socket_path: &Path,
         expected_bus_pid: i32,
         expected_owner_pid: u32,
         expected_owner_uid: u32,
     ) -> io::Result<(Connection, OwnedUniqueName, Proxy<'static>)> {
         let socket = UnixStream::connect(socket_path).await?;
         let peer = socket.peer_cred()?;
         if peer.pid() != Some(expected_bus_pid) || peer.uid() != expected_owner_uid {
             return Err(denied("system bus listener does not belong to system PID 1"));
         }
         let conn = zbus::connection::Builder::unix_stream(socket)
             .build().await.map_err(io::Error::other)?;
         let broker = zbus::fdo::DBusProxy::new(&conn).await.map_err(io::Error::other)?;
         let owner: OwnedUniqueName = broker
             .get_name_owner(BUS_NAME.try_into().map_err(io::Error::other)?)
             .await.map_err(io::Error::other)?;
         let pid = broker.get_connection_unix_process_id((&owner).into()).await.map_err(io::Error::other)?;
         let uid = broker.get_connection_unix_user((&owner).into()).await.map_err(io::Error::other)?;
         if (pid, uid) != (expected_owner_pid, expected_owner_uid) {
             return Err(denied("systemd bus owner is not system PID 1"));
         }
         let manager = systemd_proxy(&conn, &owner, MANAGER_PATH.try_into().map_err(io::Error::other)?, MANAGER).await?;
         Ok((conn, owner, manager))
     }
     ```
   - `stress_physical04::proxy()` 签名改为接受 `&OwnedUniqueName`，`manager`、`unit`、`service` 与 `props`（`org.freedesktop.DBus.Properties`，供 §4.3 `try_exit()` 调用 `GetAll`）全部使用 `.destination(owner.clone())` 钉死在已认证的 PID 1 / UID 0 唯一总线连接名上（不再使用公知名 `BUS_NAME`）；`PhysicalScope` 保留 `_owner: OwnedUniqueName`（与 Section 1 对 `RefUnit` 的去留决策完全正交）。
   - SELinux 兼容性核实：`plugins/manager.rs` 在同一 `isgd_t` 域内已调用相同 `org.freedesktop.DBus` 接口并在 Rocky 8/9/10 Enforcing 通过，无需新增任何 `isg.te` 权限。

#### 变异测试（`crates/isgd/src/stress_physical04.rs`）
1. **目录与套接字模式矩阵单测**：
   - 正常 `0o700` 目录 + `0o600` 套接字 → `Ok(())`。
   - 目录分别改为 `0o755`、`0o750`、`0o711`、`0o770`、`0o2700`（sgid）、`0o1700`（sticky）、符号链接、`gid != expected_gid`，以及套接字改为 `0o660`/`0o644`/普通文件 → 全部必返 `PermissionDenied`。
   - 变异验证：将 `mode & 0o7777 != 0o700` 临时回退为 `mode & 0o022 != 0` 或移除 `parent.gid() != expected_gid` → 单测必败，恢复后通过。
2. **私有 `dbus-daemon` 认证与唯一名钉死单测**（复用 `plugins/manager.rs:624-725` 的 `dbus-daemon --session` 夹具）：
   - 用例 A：传入 `expected_bus_pid = 1` 连接非 PID 1 测试总线 → 必在 D-Bus 握手前失败。
   - 用例 B：匹配监听 PID，但 `expected_owner_pid = 1` 而 mock 服务为当前测试 PID → 必在 `get_connection_unix_process_id` 失败。
   - 用例 C：成功连接并钉死 `owner` 后，由第二个连接抢占/替换公知名 → `manager` 代理调用仍路由至原 `OwnedUniqueName`（若原连接释放则确定性报错，绝不误发给冒充者）。
   - 变异验证：临时将 `systemd_proxy` 的 `.destination(owner.clone())` 改回 `.destination(BUS_NAME)` → 用例 C 必败，恢复后通过。

---

### 5.3 RPM `%pre` 与 DEB `postinst` 账户卫生一致性（`packaging/rpm/isg.spec`）

#### 根因与跨发行版关键差异
对比 `packaging/deb/postinst:9-58` 与 `packaging/rpm/isg.spec:148-194`，RPM `%pre` 存在 4 处缺失 + 2 处 EL 专属陷阱：
1. **缺少组反向查询与 `/etc/group` 重复 GID 检查**：`isg.spec:154-159` 未检查 `getent group "$gid"` 反查名一致性，也未扫描 `/etc/group` 重复 GID（`deb/postinst:11-16`）。
2. **缺少本地 `files` NSS 来源校验**：`isg.spec:169-182` 未校验 `getent -s files passwd isg-compute`（及本地 `/etc/group` 来源），允许远端 LDAP/SSSD 账户冒充或遮蔽本地 `isg-compute`；且 `L178` 使用 `getent passwd | while ...` 会全量拉取企业目录并在无 `pipefail` 时吞掉 `getent` 失败。
3. **缺少锁定密码断言**：`isg.spec` 完全未验证 `isg-compute` 处于密码锁定状态（`deb/postinst:48-50`），预存在的可登录/空密码 `isg-compute` 账户会被放行。
4. **必须规避的 EL8/9/10 双重陷阱**：
   - **陷阱 A（`passwd -S` 状态码差异）**：Debian/Ubuntu 的 `shadow` 版 `passwd -S` 输出 **`L`**，而 RHEL/Rocky 8/9/10 的 Red Hat `passwd`（`passwd-0.80`）输出 **`LK`**（解锁为 `PS`，空密码为 `NP`）！若直接照抄 `deb/postinst:48` 的 `$2 == "L"`，所有 Rocky/RHEL/UBI 安装必在 `%pre` 报错失败。
   - **陷阱 B（`Requires(pre)` 与离线 UBI 依赖）**：`isg.spec:63` 当前为 `Requires(pre): shadow-utils, glibc-common, coreutils`，极简 `rockylinux` 与 `ubi` 容器默认**不预装 `passwd` RPM**（`useradd` 在 `shadow-utils`，`passwd` 在独立 `passwd` 包，且 `scripts/test-ubi.sh:37` 走离线安装）。

#### 整改设计
1. **`packaging/rpm/isg.spec:63` 与离线测试同步（推荐方案 A：显式 `passwd -S` + 本地 shadow 双检）**：
   - 更新 `isg.spec:63`：`Requires(pre): shadow-utils, glibc-common, coreutils, passwd, gawk`
   - 同步在 `scripts/test-ubi.sh:37` 与 `.github/workflows/linux.yml:354` 的容器基础包清单补入 `passwd gawk`（使离线 UBI 与 Rocky 容器测试一致）。
   - *(零新增依赖备选方案 B：若需严格保持 `Requires(pre)` 不引入 `passwd`/`gawk`，可用纯 POSIX `while IFS=: read` 扫 `/etc/group`、`/etc/passwd` 并用 `getent -s files shadow isg-compute` 校验第 2 域匹配 `'!'*|'*'*` 且 `/etc/passwd` 第 2 域为 `x`，仅在 `/usr/bin/passwd` 存在时追加 `passwd -S`。但推荐方案 A 以实现与 `deb/postinst:48` 的逐项显式对齐。)*
2. **`packaging/rpm/isg.spec:%pre` 精确逻辑**（同时在 `packaging/deb/postinst:9-18` 补齐本地组 GID 来源校验实现双向齐平）：
   ```sh
   %pre
   set -eu
   export LC_ALL=C
   identity_error() { echo "isg: $*" >&2; exit 1; }
   group_gid() {
       gid=$(getent group "$1" | cut -d: -f3)
       case "$gid" in ''|*[!0-9]*) identity_error "invalid GID for $1" ;; esac
       [ "$gid" -gt 0 ] || identity_error "$1 must have a nonzero GID"
       [ "$(getent group "$gid" | cut -d: -f1)" = "$1" ] ||
           identity_error "group $1 must have its own nonzero GID"
       local_gid=$(getent -s files group "$1" | cut -d: -f3)
       [ "$gid" = "$local_gid" ] ||
           identity_error "group $1 must originate from local /etc/group"
       if [ "$1" = isg-compute ] && [ "$(getent group "$1")" != "$(getent -s files group "$1")" ]; then
           identity_error "isg-compute group must be purely local"
       fi
       if ! awk -F: -v name="$1" -v gid="$gid" '$3 == gid && $1 != name { exit 1 }' /etc/group; then
           identity_error "group $1 shares a local GID"
       fi
       printf '%s\n' "$gid"
   }
   for group in isg-admin render isg-compute; do
       getent group "$group" >/dev/null || /usr/sbin/groupadd --system "$group"
   done
   admin_gid=$(group_gid isg-admin)
   render_gid=$(group_gid render)
   compute_gid=$(group_gid isg-compute)
   if [ "$compute_gid" -eq "$admin_gid" ] || [ "$compute_gid" -eq "$render_gid" ] || [ "$admin_gid" -eq "$render_gid" ]; then
       identity_error "isg-compute, render and isg-admin must have distinct GIDs"
   fi
   if ! getent passwd isg-compute >/dev/null; then
       /usr/sbin/useradd --system --gid isg-compute --no-create-home --home-dir /nonexistent \
           --shell /sbin/nologin --no-log-init --comment 'ISG compute worker' isg-compute
   fi
   compute_uid=$(id -u isg-compute)
   if [ "$compute_uid" -le 0 ] || [ "$(id -g isg-compute)" -ne "$compute_gid" ] ||
       [ "$(getent passwd "$compute_uid" | cut -d: -f1)" != isg-compute ] ||
       [ "$(getent passwd isg-compute)" != "$(getent -s files passwd isg-compute)" ]; then
       identity_error "isg-compute must own a local, non-root UID and its primary group"
   fi
   if ! awk -F: -v uid="$compute_uid" '$3 == uid && $1 != "isg-compute" { exit 1 }' /etc/passwd; then
       identity_error "isg-compute shares a local UID"
   fi
   case "$(getent -s files passwd isg-compute | cut -d: -f7)" in
       /sbin/nologin|/usr/sbin/nologin|/bin/false|/usr/bin/false) ;;
       *) identity_error "isg-compute must use a non-login shell" ;;
   esac
   if ! passwd -S isg-compute | awk '$1 == "isg-compute" && ($2 == "LK" || $2 == "L") { locked=1 } END { exit !locked }'; then
       identity_error "isg-compute requires a locked password"
   fi
   shadow_hash=$(getent -s files shadow isg-compute | cut -d: -f2)
   case "$shadow_hash" in
       '!'*|'*'*) ;;
       *) identity_error "isg-compute must have a locked local shadow entry" ;;
   esac
   memberships=$(id -G isg-compute)
   for gid in $memberships; do
       if [ "$gid" -ne "$compute_gid" ] && [ "$gid" -ne "$render_gid" ]; then
           identity_error "isg-compute belongs to an unexpected supplementary group"
       fi
   done
   ```
   *(注：对 `isg-admin`/`render` 仅校验 `local_gid == gid` 而不强制整行相等，可兼容企业环境 SSSD `files [SUCCESS=merge] sss` 合并管理员成员列表，同时仍彻底阻止非本地 GID 伪造；对 `isg-compute` 则强制组与用户均与 `files` 逐字一致。)*

#### 变异测试（新增一次性容器脚本 `scripts/test-rpm-pre-hygiene.sh`，接入 Rocky 容器 CI）
在一次性 Rocky 8/9/10 容器中对 `isg-*.rpm` 执行 4 项负向变异后再验干净安装通过：
1. **重复 GID**：向 `/etc/group` 追加与 `isg-compute` 同 GID 的 `dup-compute` → `dnf/rpm` 安装必在 `%pre` 失败并输出 `shares a local GID`；删除后通过。
2. **重复 UID**：向 `/etc/passwd` 追加与 `isg-compute` 同 UID 的 `dup-user` → `%pre` 必失败并输出 `shares a local UID`；删除后通过。
3. **未锁定/空密码**：预建 `isg-compute` 并分别执行 `echo 'isg-compute:x' | chpasswd`（`PS`）和 `passwd -d isg-compute`（`NP`）→ `%pre` 必失败并输出 `requires a locked password`；执行 `passwd -l isg-compute`（`LK`）后通过。
4. **非本地 NSS 来源**：通过 `PATH` 注入 mock `getent` 使 `getent passwd isg-compute` 与 `getent -s files passwd isg-compute` 不一致（及 `getent group` 与 `getent -s files group` GID 不一致）→ `%pre` 必失败；恢复系统 `getent` 后通过。

---

### 5.4 插件保留提供者黑名单（`crates/isg-telemetry-bus/src/plugin.rs:72-80`）

#### 根因与影响分级（基于 `v0.4.0` 源码静态审计）
- `crates/isg-telemetry-bus/src/plugin.rs:72-80` 当前仅拒绝 5 个保留名：`"nvml" | "hid-psu" | "sim.nvml" | "sim.hid-psu" | "sim.tachometer"`，`crates/isgd/src/plugins.rs:234` 仅委托 `binding.validate()`。
- **实时 `TelemetryBus` 碰撞风险**：`"sim.scanner"` 实际进入 `TelemetryBus`（`isg-sim/src/sensors.rs:268-269` → `machine.rs:679` → `lifecycle.rs:414,760` → `set_provider_epoch`）。若 root 清单命名为 `"sim.scanner"`，插件先于首次 `Work::Poll` 打开会话会导致原生 `set_provider_epoch` 触发 `Conflict`（`lib.rs:279-284`），反之插件 `Update::Opened` 触发 `Permission`（`plugin.rs:185-190`）。
- **预防性命名空间隔离**：v0.4 其余 4 个原生提供者（`"sim.pcie"`、`isg-sim/src/sensors.rs:267`；`"amdgpu-sysfs"`、`isg-amdgpu/src/sensors.rs:8`；`"sim-amdgpu"`、`isg-amdgpu/src/simulation.rs:9`；`"drm-sysfs"`、`isgd/src/drm_display04.rs:11`）当前仅走 `gpu.observations` 而不进 `TelemetryBus`，但提前列入保留黑名单可消除界面视觉仿冒与未来并入总线的碰撞风险。

#### 整改设计
1. 在 `crates/isg-telemetry-bus/src/plugin.rs` 定义公开常量并在 `PluginBinding::validate()` 中执行 ASCII 大小写不敏感匹配（防止 `"Sim.Scanner"`/`"AMDGPU-SYSFS"` 视觉仿冒）：
   ```rust
   pub const RESERVED_NATIVE_PROVIDERS: [&str; 10] = [
       "nvml",
       "hid-psu",
       "sim.nvml",
       "sim.hid-psu",
       "sim.tachometer",
       "sim.scanner",
       "sim.pcie",
       "amdgpu-sysfs",
       "sim-amdgpu",
       "drm-sysfs",
   ];
   ```
   ```rust
   if RESERVED_NATIVE_PROVIDERS
       .iter()
       .any(|reserved| self.provider.eq_ignore_ascii_case(reserved))
   {
       return Err(IsgError::new(
           ErrorKind::Permission,
           "provider name belongs to a host adapter",
       ));
   }
   ```
2. **跨 crate 自动防漏守卫**：在 `crates/isgd` 单测中（该 crate 同时依赖 `isg-sim`、`isg-amdgpu`、`isg-telemetry-bus` 与 `drm_display04`），采样 `VirtualHardware::readings()`、`VirtualHardware::observe_gpu()`、`SimAmd::observe()`、`drm_display04` 常量与 `isg-amdgpu` 提供者名，自动断言**所有原生发出的 `provider` 与 `key.provider` 均被 `PluginBinding::validate()` 拒绝**（`ErrorKind::Permission`）。后续新增原生提供者时若漏加黑名单，CI 立即阻断。

#### 变异测试
- `crates/isg-telemetry-bus/src/plugin.rs` 单测遍历全部 10 个名称（含大小写变体如 `"Sim.Scanner"`、`"AMDGPU-SYSFS"`）均断言返回 `ErrorKind::Permission`，并断言合法自定义名（`"lab-psu"`、`"passive.psu"`）返回 `Ok(())`；`crates/isgd/src/plugins.rs` 同步断言清单加载拒绝 `"sim.scanner"` 等。
- 变异验证：从 `RESERVED_NATIVE_PROVIDERS` 临时移除 `"sim.scanner"` 或任意 1 个新增名 → 上述单测与跨 crate 自动防漏守卫均必败，恢复后通过。

---

### 5.5 CI 与测试套件盲区闭环（5 项全覆盖）

#### 5.5.1 接入 2 个长期未运行的 `#[ignore]` 测试
1. **`crates/isg-compute-worker/src/self_check.rs:143-162`（`software_readback_bit_error`）**：
   - **现状**：`linux.yml` 仅在 `gui-smoke:224` 装了 `libvulkan1 mesa-vulkan-drivers` 且只跑无错路径 `--self-check-vulkan-software`，从未运行注入 1-bit 读回错的 `software_readback_bit_error`。
   - **接入**：在 `.github/workflows/linux.yml` `rust` job 的 `apt-get install`（`L41`）增加 `libvulkan1 mesa-vulkan-drivers`，在 `L51` 后新增非 root 步骤：
     ```yaml
     - name: Verify software Vulkan readback bit-error detection
       run: |
         test "$(id -u)" -ne 0
         cargo "+$RUST_VERSION" test --locked --offline -p isg-compute-worker \
           -- --ignored --exact self_check::tests::software_readback_bit_error --nocapture
     ```
   - **变异测试**：临时注释 `device.inject_readback_bit_error(65_537)` 或令 `error_count` 忽略翻转位 → 该步骤必败；恢复后通过。

2. **`crates/isgd/src/stress_physical04.rs:420-437`（`packaged_scope_confirms_clean_exit_without_dispatching_gpu_work`）**：
   - **现状**：`scripts/test-package.sh:565` 仅运行 Python 版 `test-installed-compute.py`（调用 `systemctl show`），从未执行 `isgd` 真实的 Rust `stress_physical04::connect()` / `try_exit()` / `release()` 状态机——这正是 `RefUnit` 路径在发布前未暴露于包安装测试的直接原因之一。
   - **接入（Ubuntu VM + 四机演练双通）**：
     - 在 `linux.yml` `rust` job（Ubuntu 24.04）或 `rocky-build` 容器（EL8 `glibc 2.28`，可跨 Ubuntu 22/24/26 及 Rocky 8/9/10 通用，不进入正式发布资产）编译 `isgd` 测试二进制（`cargo test --locked --offline -p isgd --bin isgd --no-run --message-format=json`）并作为 CI 内部测试产物（如 `isgd-scope-test-bin`）传递至 `distro` job。
     - 在 `scripts/test-package.sh:565`（`python3 -B scripts/test-installed-compute.py` 之后、`isgd.service` 与 `isg-compute.socket` 处于活跃态时）支持环境变量 `ISG_INSTALLED_SCOPE_TEST_BIN`（在 Ubuntu VM CI 与 `scripts/rehearse-v04.py --scope-test-bin` 传入时强制执行）：
       ```bash
       if [[ -n ${ISG_INSTALLED_SCOPE_TEST_BIN:-} ]]; then
           env LC_ALL=C TMPDIR="$work" "$ISG_INSTALLED_SCOPE_TEST_BIN" \
               --ignored --exact stress_physical04::tests::packaged_scope_confirms_clean_exit_without_dispatching_gpu_work --nocapture
       fi
       ```
     - 注：此测试以 root (`unconfined_t`) 验证 `stress_physical04.rs` 自身的 D-Bus `SO_PEERCRED`、`OwnedUniqueName`、cgroup 与 `try_exit()` 逻辑；SELinux `isgd_t` 域内访问仍由 Section 1 的 `check-compute-policy.py` 与受限进程实测共同闭环。
   - **变异测试**：在测试前临时将 `/run/isg-compute` 改为 `0o755`（同时检验 5.2）或停止 `isg-compute.socket` → 测试必败；恢复后通过。

#### 5.5.2 消除 `crates/isg-sim/tests/{socket.rs,storage_paths.rs}` 非 root 静默空跑
- **现状**：`crates/isg-sim/tests/socket.rs:188-192`（连同仅由其拉起的子夹具 `L164-169`）与 `crates/isg-sim/tests/storage_paths.rs:155-158` 在 `geteuid() != 0` 时直接 `return;`，而 `linux.yml:51` 以普通用户执行，导致两项权限测试在 CI 中静默报告 `ok` 却零断言。
- **整改设计**（完全对齐 `crates/isg-config/tests/ancestor_permissions.rs:72-75` 与 `linux.yml:52-73` 现有范式）：
  1. 为 `kernel_listener_uid_is_checked_before_the_first_frame_when_run_as_root` 与 `foreign_owned_synthetic_entries_are_refused_when_run_as_root` 加上 `#[ignore = "requires root to test foreign UID/GID ownership"]`，并将 `if geteuid() != 0 { return; }` 替换为硬断言 `assert_eq!(unsafe { libc::geteuid() }, 0, "must run as root");`。
  2. 为 `foreign_listener_fixture`（`socket.rs:164-169`）加上 `#[ignore = "child helper spawned by root listener test"]`，并将 `socket.rs:200` 改为 `.args(["--ignored", "--exact", "foreign_listener_fixture"])`（对标 `isg-telemetry-bus/tests/plugin.rs:238-240`）。
  3. 在 `linux.yml` `rust` job（`L60` 后）新增独立 root 步骤，使用 `chmod 0711` 根属临时目录（确保降权为 UID `65534` 的子进程可穿越父目录进入 `0o711` 夹具目录，同时满足 `VirtualHardware::open` 祖先权限要求）：
     ```yaml
     - name: Exercise simulator root socket peer-UID and foreign storage ownership checks
       run: |
         set -euo pipefail
         mapfile -t bins < <(cargo "+$RUST_VERSION" test --locked --offline -p isg-sim \
           --test socket --test storage_paths --no-run --message-format=json | python3 -B -c '
         import json, sys
         found = {r["target"]["name"]: r["executable"]
                  for r in (json.loads(l) for l in sys.stdin)
                  if r.get("executable") and r.get("target", {}).get("name") in ("socket", "storage_paths")}
         print(found["socket"]); print(found["storage_paths"])')
         scratch=$(sudo -n mktemp -d /var/tmp/isg-sim-root.XXXXXXXX)
         trap 'sudo -n rmdir -- "$scratch"' EXIT
         sudo -n chmod 0711 "$scratch"
         sudo -n env LC_ALL=C TMPDIR="$scratch" "${bins[0]}" --ignored --exact kernel_listener_uid_is_checked_before_the_first_frame_when_run_as_root --nocapture
         sudo -n env LC_ALL=C TMPDIR="$scratch" "${bins[1]}" --ignored --exact foreign_owned_synthetic_entries_are_refused_when_run_as_root --nocapture
     ```
- **变异测试**：① 不加 `sudo` 执行 `--ignored --exact` → 必在 `assert_eq!(geteuid(), 0)` 失败（杜绝静默空过）；② 临时关闭 `isg-sim` 的监听端 `SO_PEERCRED` UID 校验或属主校验后以 `sudo` 运行 → 对应测试必败；恢复后通过。

#### 5.5.3 systemd 单元静态回归门禁（`InaccessiblePaths` + `TemporaryFileSystem=/run:ro` + `PrivateNetwork=yes`）
- **现状**：`d1ff6b9` 修复了 `isg-compute@.service:46` 缺失 `InaccessiblePaths` 导致的控制套接字可见漏洞，但目前仅依赖耗时长的 Ubuntu VM 运行时检查（`test-installed-compute.py:94-100`），缺少编译前静态防回退检查。
- **整改设计**：新增零依赖 Python 3 静态检查脚本 `scripts/check-systemd-units.py`，接入 `linux.yml` `rust` job、`packaging/rpm/isg.spec:%check`（检查 `%{buildroot}%{unitdir}`）与 `packaging/deb/build.sh`（检查 `$stage${unit%/*}`）：
  - 按 systemd 列表语义顺序解析 `isg-compute@.service`（空赋值 `Key=` 清空前值，后续行追加），强制断言：
    1. `InaccessiblePaths` 最终生效集合**必须包含** `{"-/run/isg", "-/run/isg-compute", "-/run/isg-sim", "-/run/dbus"}`（且末尾不得被空行重置）。
    2. `TemporaryFileSystem` 最终生效值包含 `"/run:ro"`，且无 `/run:rw`。
    3. `PrivateNetwork == "yes"`。
    4. 核心沙箱不变量：`User=isg-compute`、`Group=isg-compute`、`SELinuxContext=system_u:system_r:isg_compute_t:s0`、`NoNewPrivileges=yes`、`PrivateTmp=yes`、`PrivateDevices=yes`、`ProtectSystem=strict`、`ProtectHome=yes`、`CapabilityBoundingSet=`（空）、`AmbientCapabilities=`（空）、`RestrictAddressFamilies=AF_UNIX`、`DevicePolicy=closed`、`KillMode=control-group`、`SendSIGKILL=yes`；`BindPaths`/`DeviceAllow` 仅限 `/dev/dri/renderD128..191`（核心模板不得出现 `card*`/`kfd`/`mem`/`port`/`nvidiactl`）；`BindReadOnlyPaths` 不得包含 `/run/isg*` 或 `/run/dbus*`。
  - 同步断言 `isg-compute.socket`：`ListenStream=/run/isg-compute/worker.sock`、`Accept=yes`、`SocketUser=root`、`SocketGroup=root`、`SocketMode=0600`、`DirectoryMode=0700`、`RemoveOnStop=yes`。
- **变异测试（`tests/test_check_systemd_units.py`，接入 `rust` job）**：在临时副本上逐一变异：① 删除 `-/run/isg-sim`；② 在 `L46` 后追加重置行 `InaccessiblePaths=`；③ 将 `TemporaryFileSystem=/run:ro` 改为 `/run:rw`；④ 将 `PrivateNetwork=yes` 改为 `no`；⑤ 将 `isg-compute.socket` `DirectoryMode` 改为 `0755` → 5 项均必触发非零退出；原始目录必通过。

#### 5.5.4 `stress.comp` → `stress.spv` 可复现与洁净室完整性检查
- **现状**：`crates/isg-compute-worker/shaders/stress.comp`（636 B, SHA-256 `5bd743cb...`）与预编译嵌入字节码 `stress.spv`（1,776 B, SHA-256 `a143ea2e...`，`glslangValidator 15.1.0` + `SPIRV-Tools 2025.1` 生成，`docs/V04-COMPUTE-WORKER.md:71-85`）目前无任何 CI 自动校验。
- **关键工程注意**：Ubuntu 24.04 apt 自带 `glslang-tools 14.x`，与签入产物使用的 `15.1.0` 存在 SPIR-V generator ID 及 SSA ID 排版差异，直接用未锁定版本的 `glslangValidator` 做逐字节 `cmp` 会产生伪失败。
- **双层校验设计（`scripts/check-shader.py` + `linux.yml`）**：
  - **Tier 1（无外部工具依赖，每次 `rust` job 必跑）**：
    1. 校验 `stress.comp` 与 `stress.spv` 字节数、4 字节对齐、SPIR-V 魔数 `0x07230203` 及与 `crates/isg-compute-worker/shaders/SHA256SUMS`（或脚本内固定摘要）一致。
    2. 内置 SPIR-V 词流解析器，硬断言**零调试/路径泄漏 opcode**（`OpSource`/`OpSourceContinued`/`OpSourceExtension`/`OpName`/`OpMemberName`/`OpString`/`OpLine`/`OpNoLine`/`OpModuleProcessed` 计数全为 0），且仅包含合法入口点 `"main"`、扩展 `"GLSL.std.450"`、`LocalSize=(64,1,1)`、`set=0 binding=0/1` 存储缓冲及常量 `0x85ebca6b`。
  - **Tier 2（编译器与验证器校验，接入 `linux.yml` `rust` job）**：
    1. 使用固定版本的 `glslangValidator` 与 `spirv-val`（推荐：二选一固化——要么在 CI 缓存并校验官方 `glslang 15.1.0` + `SPIRV-Tools 2025.1` 二进制 SHA-256，要么统一改用 Ubuntu 24.04 `glslang-tools`/`spirv-tools` 重编一次 `stress.spv` 并更新文档摘要表；固化后两者均可实现 100% 确定性逐字节 `cmp`）。
    2. 执行 `spirv-val --target-env vulkan1.1 crates/isg-compute-worker/shaders/stress.spv`。
    3. 从 `stress.comp` 临时重编：`glslangValidator -V --target-env vulkan1.1 -g0 -S comp -o "$tmp/stress.spv" crates/isg-compute-worker/shaders/stress.comp`，校验 `spirv-val` 并执行 `cmp -s "$tmp/stress.spv" crates/isg-compute-worker/shaders/stress.spv`（未锁版本环境下退化校验双方均过 `spirv-val` 且零调试指令，避免遗漏语法漂移）。
- **变异测试**：① 修改 `stress.comp` 常量（`0x85ebca6b` → `0x85ebca6c`）而不重编 `stress.spv` → Tier 1 摘要与 Tier 2 重编比对均必败；② 去掉 `-g0` 重编注入 `OpName`/`OpSource` → Tier 1 调试指令扫描必败；③ 翻转 `stress.spv` 任意 1 字节 → Tier 1 与 `spirv-val` 必败；恢复原文件全部通过。

#### 5.5.5 清理 `packaging/udev/70-isg.rules` 库存标签漂移
- **现状**：`packaging/udev/70-isg.rules:1-3` 仅标记 `ATTR{vendor}=="0x10de", ATTR{class}=="0x03*"`，遗漏了 v0.4 已支持的 AMD 厂商 `0x1002` 与处理加速器 PCI 类 `0x12*`（对应 `crates/isg-amdgpu/src/sysfs.rs:166,178` 的 `0x1002` 与 `class >> 16` ∈ `{0x03, 0x12}`，以及数据中心计算卡如 Instinct / H100）。
- **整改设计（`packaging/udev/70-isg.rules:1-3`）**：
  ```udev
  # Mark NVIDIA and AMD PCI display and processing-accelerator controllers for
  # inventory. Permissions and driver binding follow the host's existing rules.
  # The control endpoint is isgd.sock.
  SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x03*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"
  SUBSYSTEM=="pci", ATTR{vendor}=="0x1002", ATTR{class}=="0x03*|0x12*", ENV{ISG_GPU_CANDIDATE}="1"
  ```
  - 第 5–7 行被动 HID 规则（`ISG_PASSIVE_HID`、`TAG-="uaccess"`、`MODE="0440"`、`SECLABEL`）原样保留。`scripts/test-package.sh:463` 与 `scripts/rehearse-v04.py:253` 自动按该源文件校验 RPM/DEB 产物字节一致性。
  - 新增静态校验 `scripts/check-udev-rules.py` 并在 `linux.yml` `rust` job（Ubuntu 24.04）同时执行 `udevadm verify packaging/udev/70-isg.rules` 与合成 PCI 匹配断言：
    - 必命中：`(0x10de, 0x030000)`、`(0x10de, 0x030200)`、`(0x10de, 0x120000)`、`(0x1002, 0x030000)`、`(0x1002, 0x038000)`、`(0x1002, 0x120000)`。
    - 必不命中：`(0x8086, 0x030000)`（Intel）、`(0x1002, 0x040300)`（AMD HDMI 音频子功能）、`(0x10de, 0x040300)`（NVIDIA HDMI 音频）、`(0x1002, 0x0c0330)`（USB）。
    - 安全红线：PCI 规则行不得包含 `MODE=`、`OWNER=`、`GROUP=` 或 `TAG+="uaccess"`。
- **变异测试**：临时删去 `0x1002` 行、删去 `|0x12*`、或给 PCI 行加入 `MODE="0666"` → `check-udev-rules.py` 均必败；恢复后通过。

---

### 5.6 落地实施顺序建议（原版 v0.4.0 实卡基线采证完成后）
1. **`Stage 1`（核心运行态、协议与安全对齐，与 §4 同步落地）**：5.4 保留提供者黑名单 → 5.2 `stress_physical04.rs` 权限与 D-Bus 对齐（与 §4.3 合并实施）。
2. **`Stage 2`（无条件打包卫生、CI 盲区闭环与 AMD 实机 CLI，与 §1/§2/§3 无条件项同步落地）**：5.5.1–5.5.5 测试与静态门禁补齐（含 `#[ignore]` 测试接入、非 root 静默空跑消除与 `scripts/check-systemd-units.py` / `check-shader.py` / `check-udev-rules.py`）→ 5.3 RPM `%pre` 账户卫生对齐（同步更新 `isg.spec`、`test-ubi.sh`、`linux.yml` 与 `deb/postinst` 组来源对称性）→ 5.1 AMD 实机 `accept --hardware` / `--readonly` 与 `docs/HARDWARE-ACCEPTANCE.md` 更新（与 §2.2 (3) 合并实施）。
