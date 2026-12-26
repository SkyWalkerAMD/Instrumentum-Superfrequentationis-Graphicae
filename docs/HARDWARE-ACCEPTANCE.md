# 实体 GPU（NVIDIA / AMD）与数字电源实机验收

`isgctl accept --hardware` 支持按 `gpu.inventory` 自动识别厂商并分发验收路径：对 NVIDIA 实体卡执行 6 步限时、向下调节的可逆试用并核对看门狗恢复与外部风扇所有权（默认省略 `profile` 以保持 v0.3 线缆兼容）；对 AMD 实体卡执行 7 步 `amd_v04` 流程（免 NVML、免 UUID，覆盖只读遥测、OverDrive 回读、物理写拒绝验证与独立 `vram`／`interconnect` 硬件 Vulkan 压测）；加上 `--readonly` 时对任一厂商均执行零写入的 5 步 `v04_readonly` 流程。每次只签收实际测过的 GPU、驱动、固件、权限及连接器。目前尚无实体 NVIDIA／AMD 显卡或数字电源现场签收记录，以下给出 NVIDIA 与 AMD 实机及数字电源验收标准；完整的原版 `v0.4.0` 分阶段实体 GPU 基线采证规程见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)，实卡回执归档前须经 [`scripts/check-physical-gpu-receipt.py`](../scripts/check-physical-gpu-receipt.py) 校验模式与隐私门禁，针对 `v0.5.0` 预发布候选包的整改复测与打标签阻塞清单见 [0.5 预发布说明](V05-PRERELEASE-NOTES.md)。模拟报告中的 `mode` 为 `sim`。[无卡复现](../README.md#无卡体验) · [AMD 遥测与只读基线](V04-AMD.md) · [0.5 预发布说明](V05-PRERELEASE-NOTES.md) · [回执校验门禁](../scripts/check-physical-gpu-receipt.py) · [32 项硬件能力判定表](discovery/deep/15-revised-linux-feasibility.md)

## 首次枚举与基线

### v0.4 独立计算的现场记录

从当前机器的 `isgctl --json telemetry gpu` 选择一块实体 GPU，记录其 BDF、厂商、实例代次、可用 UUID 和传感器状态。将完整 BDF 赋给 `bdf`，以有启动权限的账户执行以下命令。每次申请的工作量是待比较的 32 位结果数量。较大的运行编号需用支持整数精度的解析器保存。

```sh
isgctl --json telemetry gpu --device "$bdf" > gpu-before.json
isgctl --json stress start --device "$bdf" --workload vram \
    --expected-min-work 65539 --timeout-ms 30000 --seed 17 > job.json
run=$(python3 -c 'import json; print(json.load(open("job.json"))["run_id"])')
isgctl --json stress status --device "$bdf" --run-id "$run"
```

重复查询到 `termination_reason` 有值。实体通过记录须同时具备所选绑定、`simulated=false`、硬件 Vulkan 后端、`completed`、零数据错误，以及达到请求下限的已比对工作量。将负载改为 `interconnect` 可独立验收往返传输。显存时间戳计量及主机往返计量分别记录 GiB/s 和 GB/s，原始字节数和时间构成复算依据。取消运行使用 `isgctl --json stress cancel --device "$bdf" --run-id "$run"`，保存终止原因及部分工作量。发起压测的 CLI 或客户端套接字在中途断开不会取消正在运行的任务，可由独立连接继续轮询至终态。

若压测期间发生 GPU 掉线（`-32005`）或同 BDF 换卡（实例代次变化），无须依赖实时枚举即可凭 `stress start` 保存的 `job.json`（完整 `StressStatus` JSON 或独立 `GpuBinding` JSON，亦支持内联 JSON 或 `-`）通过 `--binding` 找回服务保留的 `device_lost`／`cancelled` 终态证据及已完成工作量，或在轮询间隔内立即取消：

```sh
isgctl --json stress status --device "$bdf" --run-id "$run" --binding @job.json
isgctl --json stress cancel --device "$bdf" --run-id "$run" --binding @job.json
```

传入 `--binding` 时，CLI 先在本地校验绑定字段与 `--device`（传入 `StressStatus` 文件时同步核对 `run_id` 与模式），经 `whoami` 确认服务模式后直接发送 `stress.status`／`stress.cancel`；用新卡绑定查询旧 `run_id` 仍会按契约返回 `-32010`（`stale`）。未传 `--binding` 时，CLI 先查 `gpu.observations`（仅在非致命传感器／帧长错误时回落 `gpu.inventory`，绝不回落至其他 BDF），遇到 `-32005` 会提示改用 `--binding @job.json`。实体 NVIDIA 与 AMD 主机在原版 `v0.4.0` 上采集 `65536`／`65539` 尾批对比、SELinux `ausearch` 审计、Vulkan ICD 沙箱与工作进程内存／线程占用基线的完整步骤见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)。[工作进程与设备匹配](V04-COMPUTE-WORKER.md) · [CLI](V04-CLI.md)

### AMD 实体卡只读与 RADV 计算验收基线

AMD 实体卡采用**只读 `amdgpu-sysfs` 遥测 / OverDrive 回读 + `drm-sysfs` 连接器观测 + 独立 RADV / Vulkan 计算压测**路径，与 NVIDIA NVML 路径分开签收。原版 `v0.4.0` 基线采证仍按 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) 手工执行；当前 `isgctl accept --hardware` 已原生支持 AMD `amd_v04`（7 步）与 `--readonly` `v04_readonly`（5 步）自动化验机（详见下文[运行自动验机](#运行自动验机) 与 [AMD 说明](V04-AMD.md)）。

1. **前置核查（Phase A0）**：确认已装软件包 SHA-256，记录内核、Mesa / RADV / AMDVLK 版本、`/sys/module/amdgpu/parameters/ppfeaturemask`（核查 `0x4000` OverDrive 位）、`/dev/dri/renderD*` 属组（`render` vs `video`）、Vulkan ICD 清单（排查 RADV + AMDVLK 双 ICD 导致同 BDF 重复匹配而报 `unsupported`）及 SELinux 模式。
   - 若宿主机 udev 将 `/dev/dri/renderD*` 设为 `root:video`（`0660`）而非 `root:render`，**严禁**将 `isg-compute` 加入 `/etc/group` 中的 `video` 组（RPM `%pre` 与 DEB `postinst` 会显式拒绝）。应改用核心包内置的可选模板 `/usr/share/isg/compute-video-group.conf` 手工启用单元级 drop-in，并显式带 `--allow-video-group` 复核（标准 `root:render` 主机不要安装该 drop-in，默认核验脚本仍严格要求 `{isg-compute, render}`）：
     ```sh
     sudo install -d -m 0755 /etc/systemd/system/isg-compute@.service.d
     sudo install -m 0644 /usr/share/isg/compute-video-group.conf \
         /etc/systemd/system/isg-compute@.service.d/video-group.conf
     sudo systemctl daemon-reload
     sudo python3 -B scripts/test-installed-compute.py --allow-video-group
     ```
     `--allow-video-group` 会同时核对：`video` GID 非零且与 `{0, isg-admin, isg-compute, render}` 互斥、NSS 中 `isg-compute` 仍不含 `video`、活动工作进程 `Groups:` 精确为 `{isg-compute, render, video}`，且 `/dev/dri/card0`、`/dev/video0` 与 `/dev/fb0` 仍被 `PrivateDevices=yes` 隐藏。[打包与可选 drop-in](V04-PACKAGING.md) · [安装态核验脚本](../scripts/test-installed-compute.py) · [模板文件](../packaging/systemd/compute-video-group.conf)
2. **只读遥测与 OverDrive 回读（Phase A1，零写入）**：可执行 `isgctl --json accept --hardware --readonly --device "$bdf"`（普通 `monitor` 账号或管理员均可），或分步核对 `isgctl --json whoami`、`isgctl --json telemetry gpu --device "$bdf"`：`simulated=false`、`vendor="amd"`、`uuid=null`、hwmon 传感器单位、受支持版本的只读 `gpu_metrics`（未知或不支持版本保持 `unsupported`）、无读数通道不填 `0` 及 `drm-sysfs` 连接器归属。在 `0.5.0` 客户端上可直接执行 `isgctl --json amd-tuning read --device "$bdf"` 与 `isgctl --json amd-tuning write ...`（在原版 `v0.4.0` 冻结基线上仍通过 `/run/isg/isgd.sock` 帧式 JSON-RPC 调用 `amd.tuning.read`／`amd.tuning.write`）：完整 OD + 5 点风扇曲线返回 `simulated=false`，缺失或旧式 P-state 表返回 `-32004` `unsupported`，并与 `<= 4 KiB` 原始 sysfs 对照；授权账号的 `amd.tuning.write` 必须返回 `-32004` 硬拒且零 sysfs 改动，同时确认 `isgd_t` 在 SELinux Enforcing 下触发 0 条 AVC。
3. **授权 RADV 计算基线（Phase A2）**：获设备所有者授权后，可执行 `isgctl --json accept --hardware --device "$bdf" --stress-work 65539`，并分别用 `--expected-min-work 65536` 与 `65539` 运行 `vram`（GiB/s，2³⁰）和 `interconnect`（GB/s，10⁹），同时验收 `stress cancel`、超时恢复与工作进程实测 `VmHWM`/`VmRSS`/`Threads`；同步归档 SELinux Enforcing 审计（含 `RefUnit` 与 `isg_compute_t` 审计项）、`MemoryDenyWriteExecute=yes` 及 `SystemCallFilter=~@debug`（`kcmp`）表现。
4. **写入红线**：`v0.4.0` 发布证据包中的源码覆盖对照表（`evidence/coverage-136.json`）所列的 6 项 AMD `simulated_control`（规格序号 `7, 31, 32, 34, 35, 36`）在物理硬件上保持 `unsupported`，待具备实卡验证回读与回退后再另行评估。

### 已发布版本的设备与权限基线

在 GPU 驱动已经工作的 Linux 主机安装 ISG 软件包，按下列顺序记录系统与设备。普通用户即可读取服务信息。

```sh
umask 077
export ISG_SOCKET=/run/isg/isgd.sock
sudo systemctl start isgd.service
systemctl --no-pager status isgd.service
uname -r
nvidia-smi --query-gpu=uuid,pci.bus_id,name,driver_version,power.limit,power.default_limit,power.min_limit,power.max_limit --format=csv
isgctl --json probe-caps | tee isg-caps.json
isgctl --json status | tee isg-baseline.json
isgctl --json whoami | tee isg-identity.json
```

从上面 `probe-caps` 的 `devices[].identity` 核对 UUID，并输入本次测量对象的完整 BDF。多张实体卡时须显式选卡。`whoami` 应显示 `sim_mode=false`，完成写入步骤还需要当前连接 `can_write=true`。与其他控制程序协调，等当前试用、保护和维护结束后再操作。

```sh
printf 'GPU PCI BDF: '
IFS= read -r bdf
isgctl --json probe-caps --device "$bdf"
isgctl --json watch --device "$bdf" --count 5 | tee isg-watch.jsonl
```

## 运行自动验机

`isgctl accept` 先通过 `whoami` 确认模式与角色，再查询轻量 `gpu.inventory` 按设备厂商自动分发，绝不回落至 GPU 0：单卡实体主机可直接运行；多卡实体主机（含 1 张 NVIDIA + 1 张 AMD 混插）必须显式传入 `--device "$bdf"`，否则返回 `failed / device_selection_required`。若对端为旧版 v0.3 守护进程（`gpu.inventory` 返回 `-32601`），未带 `--readonly` 时自动回落至原 6 步 NVML 流程。`--mode hardware` 与 `--hardware` 等价。

新增 CLI 参数与互斥规则：

- `--readonly`：执行零写入的 5 步 `v04_readonly` 验收（报告 `profile="v04_readonly"`、`reversible_trial_secs=0`），适用于 `monitor` 只读账号或未获写入／压测授权阶段。与 `--stress-work`、`--stress-timeout-ms`、`--reversible-trial-secs` 互斥（同时传入时 CLI 返回退出码 2）。
- `--stress-work <N>`：覆盖 AMD `amd_v04` 压测步骤的 `expected_min_work`（范围 `1..=1073741824`，默认 `65539`，跨 65,536 满批与 3 字尾批）。与 `--readonly` 互斥。
- `--stress-timeout-ms <MS>`：覆盖 AMD `amd_v04` 单次压测步骤的超时上限（范围 `1000..=3600000` 毫秒，默认 `30000`，与桌面 **Acceptance** 页的 `Stress timeout (ms)` 对齐）。与 `--readonly` 互斥。
- `--reversible-trial-secs <S>`：NVIDIA 6 步可逆试用时长（`>= 1`，默认 15 秒，与 `--readonly` 互斥）；`amd_v04` 与 `v04_readonly` 报告 `reversible_trial_secs=0`。

在实体写入前，请先预录 `nvidia-smi` 或 sysfs 基线及人工恢复命令（原版 `v0.4.0` 实卡量化回滚警示见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)，量化回滚修复说明见 [NVIDIA 说明](V04-NVIDIA.md)）。把 stdout 直接写入报告文件，命令结束后仍可保留退出状态：

```sh
# 1. NVIDIA 实体卡（6 步可逆试用，需写权限）
(
    rc=0
    isgctl --json accept --hardware --device "$bdf" --reversible-trial-secs 15 > isg-accept-nv.json || rc=$?
    cat isg-accept-nv.json
    exit "$rc"
)

# 2. AMD 实体卡（7 步 amd_v04：遥测、OverDrive 回读、物理写拒绝与 vram/interconnect 压测，需写权限）
(
    rc=0
    isgctl --json accept --hardware --device "$bdf" --stress-work 65539 > isg-accept-amd.json || rc=$?
    cat isg-accept-amd.json
    exit "$rc"
)

# 3. 任一厂商只读验收（5 步 v04_readonly，零写入，monitor 或管理员账号均可）
(
    rc=0
    isgctl --json accept --hardware --readonly --device "$bdf" > isg-accept-ro.json || rc=$?
    cat isg-accept-ro.json
    exit "$rc"
)
```

模拟器命令为 `isgctl --json accept --sim`（须连接到 `isgd --sim`），默认双卡夹具仍自动选中主模拟 NVIDIA 卡 `0000:21:00.0` 并输出不含 `profile` 字段的 6 步报告以保持 v0.3 线缆兼容；可用 `isgctl --json accept --sim --readonly` 演练 NVIDIA 5 步只读路径，或用 `isgctl --json accept --sim --readonly --device 0000:7e:00.0` 演练模拟 AMD 路径（该路径绝不向 `SimAmd` 发送变更写入，步骤 4 报告 `unsupported / simulated_amd_write_enabled`）。

报告 `version=1`，包含 `mode`、可选 `profile`（默认 NVIDIA 6 步路径省略；AMD 完整路径为 `"amd_v04"`；只读路径为 `"v04_readonly"`）、`reversible_trial_secs`、`passed` 及有序的 `steps`。全部步骤均为 `passed` 时进程返回 0；任一步失败、无法验证或因前置条件未满足而跳过，整份报告返回非零。要归档所有尝试，包括未通过的报告。公开报告只输出固定原因码。BDF、UUID、账户、主机名、文件路径及原始驱动返回值只在另行保存的现场资料中核对。[CLI 实现](../crates/isgctl/src/accept.rs) · [报告协议](V03-SCANNER-PLUGINS-SPEC.md#验机与录制)

### NVIDIA 6 步可逆试用（默认 `profile` 省略）

| JSON 中的 `step` | 命令实际核对的读数或条件 | 通过时的 `reason` |
|---|---|---|
| `connection` | `whoami` 表明本次连接处于所请求的后端模式。身份的角色与写权限自洽。只读身份可以继续做前面的读操作。 | `mode_verified` |
| `probe_caps` | `probe-caps` 再次确认后端（并核对与 `gpu.inventory` 一致的 BDF／UUID），至少枚举到一张卡。BDF／UUID 唯一，并选中指定目标。 | `device_identity_verified` |
| `baseline` | 目标身份、设备状态和可读设置一致。设备已唤醒，当前没有未确认试用、阻止写入的启动保护、维护、Safeguard+ 功率钳位或未恢复的扫描。 | `baseline_read` |
| `trial_write_readback` | 单独向下调一个可恢复字段（`power.write` 接受 `"untested"`、`"verified"`、`"available"` 及 `"verified: ..."` 前缀）。已知步长时按声明步长下调一步；物理 NVML 未报步长（`step=None`）时启用有界纯向下候选梯队：优先功率帽 `[1000, 5000, 10000] mW`，其次图形偏移 `[15, 30] MHz`（仅在余量 `< 15 MHz` 时回退 `1 MHz`）。仅在前一候选安全回滚（`Restored`）且独立快照确认恢复基线后才试下一候选；遇 `Partial`／`Unknown` 立即中止并将当前或最后尝试的 `transaction_id` 传入后续看门狗检查。核对写回执 `observed != before`、`DeviceCaps::matches_readback` 通过、独立设置快照等于 `observed`，其余可读设置保持基线，看门狗已挂起。 | `changed_value_read_back` |
| `watchdog_rollback` | 硬件模式等待真实服务时钟到期。同一事务结束后，再读同一设备全部初始设置，核对已无待确认事务且设置与基线相等。模拟模式推进虚拟设备时间。 | `deadline_and_baseline_verified` |
| `external_fan_ownership` | 寻找设备上已有、可读回的外部手动目标。该通道可归还自动模式，ISG 无所有权、活跃或保存策略。请求归还自动时必须遇到所有权冲突，随后重新读取，外部设定仍在原值。 | `external_target_preserved` |

### AMD v0.4（`profile: "amd_v04"`，7 步）与只读（`profile: "v04_readonly"`，5 步）

| JSON 中的 `step` | 适用 profile | 命令实际核对的读数或条件 | 通过时的 `reason` | 常见非通过原因码 |
|---|---|---|---|---|
| `connection` | `amd_v04`、`v04_readonly` | `whoami` 模式与角色／写权限自洽。 | `mode_verified` | `mode_mismatch`、`inconsistent_role` |
| `gpu_inventory` | `amd_v04`、`v04_readonly` | `gpu.inventory` 返回匹配模式与提供者（物理 AMD 为 `amdgpu-sysfs`，允许 `uuid=null`；物理 NVIDIA 为 `nvml` 且要求 `uuid` 非空），BDF 唯一无歧义。 | `device_binding_verified` | `no_device`、`device_selection_required`、`selected_device_missing`、`ambiguous_device_identity`、`unexpected_provider` |
| `gpu_observations` | `amd_v04`、`v04_readonly` | `gpu.observations` 绑定（含 `generation`）一致，至少包含一条来自主提供者且状态 `ok`、数值有限、带有效时间戳与正 `ttl_ns` 的读数（允许 `drm-sysfs` 共存，不可用通道保持 `null`）。 | `telemetry_observed` | `telemetry_unavailable`、`device_identity_changed` |
| `probe_caps` / `baseline` | 仅 NVIDIA `v04_readonly`（步骤 3–4） | 零写入核对 `probe-caps`（与 `gpu.inventory` 绑定一致）以及 `status`／启动保护／Safeguard+／看门狗／扫描只读基线。 | `device_identity_verified`、`baseline_read` | `mode_mismatch`、`device_identity_changed` |
| `amd_tuning_read` | AMD `amd_v04`、`v04_readonly`（步骤 3） | 调用 `amd.tuning.read` 核对模式、绑定与 `tuning.validate()`。若内核未解锁 `ppfeaturemask` 或为旧式 P-state 表返回 `-32004`，记为 `unsupported / amd_tuning_read_unsupported` 且**不短路后续步骤 4–6**（便于单次收齐写拒绝与压测证据，同时整份报告 `passed` 保持 `false` 杜绝假通过）。 | `tuning_read_verified` | `unsupported / amd_tuning_read_unsupported`、`device_identity_changed` |
| `amd_write_rejection` | AMD `amd_v04`、`v04_readonly`（步骤 4） | 构造语法完全合法的 `AmdTuningWrite`（避免 `-32602` 假阳性）：实体管理员必须收到 `-32004`；`--readonly` 下的 `monitor` 只读账号必须收到 `-32003`；收到 `Ok` 或意外错误码（含 `-32602`）一律判失败；随后复核观测与绑定未变。模拟模式不发变更写，记为 `unsupported / simulated_amd_write_enabled`。 | `physical_write_rejected`（只读 `monitor` 为 `monitor_write_denied`） | `unexpected_physical_write_accepted`、`unexpected_write_rejection_code`、`permission_denied`、`amd_state_changed`、`unsupported / simulated_amd_write_enabled` |
| `stress_vram` | 仅 AMD `amd_v04`（步骤 5） | 需 `can_write=true`。以 `--stress-work` 启动 `vram` 压测并轮询至终态：核对硬件模式 `backend=vulkan_hardware`、`completed`、`data_errors=0`、`completed_work >= stress_work`、`passed=true`、`interconnect_gb_s=null`、有效 `vram_gib_s` 与 `measurement` 单位一致，且结束后绑定 `generation` 未漂移。 | `vram_workload_verified` | `permission_denied`、`unsupported / compute_backend_unsupported`、`unexpected_compute_backend`、`stress_data_mismatch`、`bandwidth_unit_mismatch`、`insufficient_work`、`stress_timed_out`、`compute_worker_exit`、`device_lost` |
| `stress_interconnect` | 仅 AMD `amd_v04`（步骤 6） | 在步骤 5 通过后运行 `interconnect` 压测，核对 `vram_gib_s=null`、有效 `interconnect_gb_s`（10⁹ GB/s）与 `measurement` 一致、`passed=true` 及结束后绑定不变。 | `interconnect_workload_verified` | 同上 |

检查每行的 `outcome` 和 `reason`。`unsupported` 表示无法取得该项实际证据，例如 `no_device`、`no_reversible_setting`、`external_fan_not_observed`、`amd_tuning_read_unsupported` 或 `compute_backend_unsupported`。`failed` 可含 `permission_denied`、`mode_mismatch`、`device_lost`、`trial_readback_mismatch`、`baseline_not_restored` 或上表所列压测／写拒绝错误码。`skipped / prerequisite_unmet` 表示尚未执行。恢复异常时，先从独立终端核对设备、服务与设置读回，保存证据再处理下一项。

前五项完成而最后一项 `unsupported` 时，保留前五项实测记录和未签收项。模拟模式可在独立虚拟设备上注入并撤回临时外部风扇设定。硬件模式只检查现场已有的外部目标。自动流程验证可读配置、事务和所有权。负载频率、风扇实际转速、连接器电流及实体 PSU 告警分别按下表实测。

## 补充实测与独立读数

1. 比较 NVML 当前设置、允许范围、步长和 ISG 能力。分别记录图形与显存偏移在指定 P-state 或旧式全域模式的读写支持。遇到权限拒绝或缺少精确回读时保留原始结果，单独记录硬件实际频率。
2. 首次功率测试选择设备允许、低于当前值且可恢复的一个档位。保留基线，应用带时限的试用，先观察配置回读，等待一次超时并核对恢复。重复同一测试后在截止前确认，再按记录的初始值恢复。对图形偏移、显存偏移和锁钟分别测试，一次只变更一个可恢复字段。
3. 风扇测试从设备自动开始，逐扇记录模式、目标、RPM 可见性及来源。接管后正常交还，再在有独立监测条件时验证真实服务的异常退出恢复；登记其他控制器已接管的通道。
4. 数字电源先确认设备身份、固件、插口与 GPU 绑定，独立记录电流与固件告警的采样时刻。用厂商支持的测试设施或模拟回放验证告警。功率保护须回读实际配置限额及驱动执行限额。已有更低上限保持原值。
5. 枚举前后以及一次真实睡眠恢复后比较 UUID／BDF、代次、能力和各源第一条新样本。记录实际 systemd、SELinux 模式和策略拒绝。异常恢复、温度测点及 RPM 由具名硬件或独立仪器验证。

如试用期间屏幕变黑，记录现场观察和同一时段的 Xid、设备失联或到期事件。可从另一终端执行 `sudo isgctl reset --device "$bdf"` 撤回未确认试用。无法操作时，记录到期或下次服务启动后的真实设置回读。

每项记录请求、调用返回、设置回读、独立测量、恢复读数和时间。为每卡保留支持、拒绝、未提供及待测的字段。GPU 路径可独立签收。签收实体电源时，保留对应提供者生效的 systemd 设备许可和系统调用过滤配置，核对物理身份、被动输入描述符、绑定与新鲜逐针测量。合成 HID 场景可以验证解码及陈旧状态。[被动 HID 接入条件](PLUGINS.md#实体-hid-的接入条件)

### 一次可逆的功率试用

在上述基线记录中核对该卡的配置功率帽。让设备所有者选一个处于本卡允许范围、且略低于当前值的 mW 设定。下面的前两次输入分别是基线回读和试验目标，按命令执行顺序写入验收记录。第一次试用故意等待截止，以观测真实回退。

```sh
printf 'Baseline power limit (mW): '; read -r original_mw
printf 'Lower supported limit (mW): '; read -r target_mw
[ "$target_mw" -lt "$original_mw" ] || exit 1
tx="power-timeout-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$tx" --timeout-s 15 --power-mw "$target_mw"
isgctl --json status --device "$bdf"
sleep 17
isgctl --json status --device "$bdf"
nvidia-smi -i "$bdf" --query-gpu=uuid,power.limit,enforced.power.limit --format=csv
```

确认第一轮已回到基线后，第二轮测试确认与主动恢复。每次确认前均核对实际配置回读。若设备报告不支持、拒写、读值未知或回退不完整，记录该结果并结束该项。

```sh
tx="power-confirm-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$tx" --timeout-s 60 --power-mw "$target_mw"
isgctl --json status --device "$bdf"
sudo isgctl --json confirm --device "$bdf" --transaction "$tx"
restore="power-restore-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$restore" --timeout-s 60 --power-mw "$original_mw"
isgctl --json status --device "$bdf"
sudo isgctl --json confirm --device "$bdf" --transaction "$restore"
```

## 桌面与硬件签收记录

安装精确匹配的 `isg` 与 `isg-gui` 包，从普通桌面账户先打开 `isg-gui --readonly`。记录发行版、包版本、CPU、会话类型、渲染器、驱动版本、GPU UUID、完整 BDF、固件及操作者的 `can_write`。确认 `whoami.sim_mode=false`。若同时签收 X11 与 Wayland，请分别登录两个原生桌面会话并记录各自结果。

| 项目 | 现场操作与证据 |
|---|---|
| 同时监控多卡 | 逐卡核对顶部 BDF 和 UUID、驱动返回的能力、核心／热点／显存温度及逐颗测点。记录传感器名称、单位、来源与采集时刻。没有读数的通道单列“未提供”。选回前一张卡后核对其草稿及样本归属。 |
| 只读与重连 | 在只读会话验证写控件状态。先结束未确认试用，再重启服务；记录离线提示、重连后的角色和第一条新样本。记录重连期间实际下发的事务与读回值。 |
| V/F 与看门狗 | 保存 256 点目标、预计有效曲线、最大／RMS 误差、钳位和可读的配置值。用同一负载的外部观测单独记录实际时钟。运行上节的低功率试用流程，核对界面倒计时、到期回退及独立设置回读。 |
| OC Scanner | 需要该后端能写入并读回逐点曲线、能施加独立负载。记录实际量子、四锚点、硬限、测试轮次及恢复后的曲线和锁。如果公共硬件后端返回 `unsupported`，按该结果登记，保留配置基线。[扫描手册](OC-SCANNER.md) |
| 独立风扇 | 逐一记录通道编号、起始所有者、模式和实际转速。试用可恢复策略后交还固件，核对其他扇的所有权与目标。对缺少 RPM 测点的通道记录独立仪器读数或标记“待实测”。 |
| 配置与启动 | 在当前卡捕获、导出、导入一个可恢复的配置；将同一文件尝试导入另一张卡，记录身份拒绝。记录启动槽位、维护状态、确认与回退。重启验收同时保留服务日志和驱动读数。 |
| 实体 PSU | 记录 PSU 型号、序列号、连接器与 GPU 的绑定、固件告警、各针 mA、样本年龄和独立仪器。只有具备对应型号的只读 HID 适配器和现场条件时才签收该行。确认告警后再次核对实际保护上限。 |
| 录制与桌面事件 | 保存一份现场 JSONL，记录实际环境中的 Safeguard+、看门狗或扫描事件及会话通知。用 `isg-gui --replay FILE` 在离线时间轴定位同一时刻，核对来源、时效与丢帧标记。[录制与离线回放](USER-GUIDE.md#录制与离线回放) |
| AMD 只读与 OverDrive 回读 | 记录内核、Mesa/RADV 版本、`ppfeaturemask`、完整 BDF、`uuid=null`、hwmon 温度/功耗/风扇/PCIe 读数、只读 `gpu_metrics`（含版本支持状态）、`drm-sysfs` 多卡/MST/无头连接器状态、`amd.tuning.read`（`simulated=false` 或 `unsupported`；`0.5.0` 支持 `isgctl amd-tuning read`）与 `amd.tuning.write` 硬拒 `-32004`（零写入证明）及 `isgd_t` 0 AVC 审计记录。 |
| AMD RADV 计算基线 | 记录单/多 ICD 清单、`/dev/dri/renderD*` 权限与属组、`vram`（GiB/s，2³⁰）及 `interconnect`（GB/s，10⁹）在 `65536`/`65539` 下的 `backend=vulkan_hardware`、`completed_work`、`data_errors=0`、`stress cancel`、超时恢复、工作进程 `VmHWM`/`VmRSS`/`Threads` 与 Enforcing 审计原始记录（RDNA2/3/4、CDNA、APU 分别签收）。 |

记录可按“时间、设备、操作、请求值、回执、配置回读、独立观测、恢复值、结论”逐行保存；标准化 `physical-gpu-receipt.v1` JSON 回执归档前须运行 `python3 -B scripts/check-physical-gpu-receipt.py <receipt.json>` 通过模式与隐私泄漏校验。Xvfb／llvmpipe 的真实窗口和模拟器日志用于签收桌面渲染及协议；实体 GPU、真实显示负载、风扇 RPM 和 PSU 仍按本表分别签收。[桌面与模拟演示](USER-GUIDE.md) · [回执校验门禁](../scripts/check-physical-gpu-receipt.py) · [0.5 预发布说明](V05-PRERELEASE-NOTES.md)
