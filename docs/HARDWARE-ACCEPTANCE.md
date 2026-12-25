# 实体 GPU（NVIDIA / AMD）与数字电源实机验收

`isgctl accept --hardware` 目前面向 NVML（NVIDIA）后端，在选定实体 GPU 上进行一次限时、向下调节的真实试用，等看门狗到期，再核对设置恢复及外部风扇所有权。每次只签收实际测过的 GPU、驱动、固件、权限及连接器。`0.4.0` 发布前没有实体 NVIDIA／AMD 显卡或数字电源实测记录，下面保留原有 NVML 可逆试用与电源签收标准；完整的 `v0.4.0` 分阶段 NVIDIA 与 AMD 实体 GPU 验收规程（先只读遥测与原版计算基线采证，再按护栏执行可逆写入）见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)。模拟报告中的 `mode` 为 `sim`。[无卡复现](../README.md#无卡体验) · [AMD 遥测与只读基线](V04-AMD.md) · [32 项硬件能力判定表](discovery/deep/15-revised-linux-feasibility.md)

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

重复查询到 `termination_reason` 有值。实体通过记录须同时具备所选绑定、`simulated=false`、硬件 Vulkan 后端、`completed`、零数据错误，以及达到请求下限的已比对工作量。将负载改为 `interconnect` 可独立验收往返传输。显存时间戳计量及主机往返计量分别记录 GiB/s 和 GB/s，原始字节数和时间构成复算依据。取消运行使用 `isgctl --json stress cancel --device "$bdf" --run-id "$run"`，保存终止原因及部分工作量。实体 NVIDIA 与 AMD 主机在原版 `v0.4.0` 上采集 `65536`／`65539` 尾批对比、SELinux `ausearch` 审计、Vulkan ICD 沙箱与工作进程内存／线程占用基线的完整步骤见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)。[工作进程与设备匹配](V04-COMPUTE-WORKER.md) · [CLI](V04-CLI.md)

### AMD 实体卡只读与 RADV 计算验收基线

AMD 实体卡在 `v0.4.0` 上采用**只读 `amdgpu-sysfs` 遥测 / OverDrive 回读 + `drm-sysfs` 连接器观测 + 独立 RADV / Vulkan 计算压测**路径，与 NVIDIA NVML 路径分开签收。纯 AMD 宿主机上 `isgctl accept --hardware` 目前要求 NVML 后端（`crates/isgctl/src/accept.rs`），记为 **N/A**，不得以该命令失败代替 AMD 实机验收。完整分阶段规程（Phase A0–A2、原始 sysfs 对照、帧式 JSON-RPC 核验与 SELinux/systemd 诊断采集）见 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) 与 [AMD 说明](V04-AMD.md)。

1. **前置核查（Phase A0）**：确认已装正式 `v0.4.0` 包 SHA-256，记录内核、Mesa / RADV / AMDVLK 版本、`/sys/module/amdgpu/parameters/ppfeaturemask`（核查 `0x4000` OverDrive 位）、`/dev/dri/renderD*` 属组（`render` vs `video`；打包脚本禁止将 `isg-compute` 加入 `video` 组）、Vulkan ICD 清单（排查 RADV + AMDVLK 双 ICD 导致同 BDF 重复匹配而报 `unsupported`）及 SELinux 模式。
2. **只读遥测与 OverDrive 回读（Phase A1，零写入）**：执行 `isgctl --json whoami`、`isgctl --json telemetry gpu --device "$bdf"`，核对 `simulated=false`、`vendor="amd"`、`uuid=null`、hwmon 传感器单位、`gpu_metrics_payload=unsupported`、无读数通道不填 `0` 及 `drm-sysfs` 连接器归属。通过 `/run/isg/isgd.sock` 帧式 JSON-RPC 调用 `amd.tuning.read`（完整 OD + 5 点风扇曲线返回 `simulated=false`，缺失或旧式 P-state 表返回 `-32004` `unsupported`，并与 `<= 4 KiB` 原始 sysfs 对照）及 `amd.tuning.write`（授权账号亦必须返回 `-32004` 硬拒，零 sysfs 改动），同时确认 `isgd_t` 在 SELinux Enforcing 下触发 0 条 AVC。
3. **授权 RADV 计算基线（Phase A2）**：获设备所有者授权后，分别用 `--expected-min-work 65536` 与 `65539` 运行 `vram`（GiB/s，2³⁰）和 `interconnect`（GB/s，10⁹），并验收 `stress cancel`、超时恢复与实测工作进程 `VmHWM`/`VmRSS`/`Threads`；同步归档 SELinux Enforcing 审计（含 `RefUnit` `USER_AVC` 与 `isg_compute_t` 审计项）、`MemoryDenyWriteExecute=yes` 及 `SystemCallFilter=~@debug`（`kcmp`）表现。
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

在已获写权限的同一账户执行（`accept --hardware` 在 `v0.4.0` 中仅支持 NVML 后端，纯 AMD 主机请按 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) 执行只读与计算验收）。`--mode hardware` 与 `--hardware` 等价。缺省试用期为 15 秒。在原版 `v0.4.0` 上执行实体写入前，请先阅读 [v0.4 实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) 中的量化步进回滚风险警示并预录 `nvidia-smi` 基线与人工恢复命令。把 stdout 直接写入报告文件，命令结束后仍可保留退出状态。模拟器命令为 `isgctl --json accept --sim`，须连接到 `isgd --sim`。默认双卡夹具可自动识别主卡，其他多卡模拟拓扑用 `--device` 指定。

```sh
(
    rc=0
    isgctl --json accept --hardware --device "$bdf" --reversible-trial-secs 15 > isg-accept.json || rc=$?
    cat isg-accept.json
    exit "$rc"
)
```

报告 `version=1`，包含 `mode`、`reversible_trial_secs`、`passed` 及有序的 `steps`。六行全部 `passed` 时进程返回 0。某项失败、无法验证或因前置条件未满足而跳过，整份报告返回非零。要归档所有尝试，包括未通过的报告。公开报告只输出固定原因码。BDF、UUID、账户、主机名、文件路径及原始驱动返回值只在另行保存的现场资料中核对。[CLI 实现](../crates/isgctl/src/accept.rs) · [报告协议](V03-SCANNER-PLUGINS-SPEC.md#验机与录制)

| JSON 中的 `step` | 命令实际核对的读数或条件 | 通过时的 `reason` |
|---|---|---|
| `connection` | `whoami` 表明本次连接处于所请求的后端模式。身份的角色与写权限自洽。只读身份可以继续做前面的读操作。 | `mode_verified` |
| `probe_caps` | `probe-caps` 再次确认后端，至少枚举到一张卡。BDF／UUID 唯一，并选中指定目标。 | `device_identity_verified` |
| `baseline` | 目标身份、设备状态和可读设置一致。设备已唤醒，当前没有未确认试用、阻止写入的启动保护、维护、Safeguard+ 功率钳位或未恢复的扫描。 | `baseline_read` |
| `trial_write_readback` | 单独向下调一个可恢复字段。优先选功率帽的一步（步长未报时请求低 1,000 mW），其次是图形偏移的一步（未报时请求低 1 MHz）。核对该档在能力范围内，事务待确认，写回执、独立设置回读与目标相等，其他可读设置保持基线，看门狗已挂起。 | `changed_value_read_back` |
| `watchdog_rollback` | 硬件模式等待真实服务时钟到期。同一事务结束后，再读同一设备全部初始设置，核对已无待确认事务且设置与基线相等。模拟模式推进虚拟设备时间。 | `deadline_and_baseline_verified` |
| `external_fan_ownership` | 寻找设备上已有、可读回的外部手动目标。该通道可归还自动模式，ISG 无所有权、活跃或保存策略。请求归还自动时必须遇到所有权冲突，随后重新读取，外部设定仍在原值。 | `external_target_preserved` |

检查每行的 `outcome` 和 `reason`。`unsupported` 表示无法取得该项实际证据，例如 `no_device`、`no_reversible_setting` 或 `external_fan_not_observed`。最后一种可在风扇一直处于固件自动时出现。`failed` 可含 `permission_denied`、`mode_mismatch`、`device_lost`、`trial_readback_mismatch` 或 `baseline_not_restored`。`skipped / prerequisite_unmet` 表示尚未执行。恢复异常时，先从独立终端核对设备、服务与设置读回，保存证据再处理下一项。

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
| AMD 只读与 OverDrive 回读 | 记录内核、Mesa/RADV 版本、`ppfeaturemask`、完整 BDF、`uuid=null`、hwmon 温度/功耗/风扇/PCIe 读数、`gpu_metrics_payload=unsupported`、`drm-sysfs` 多卡/MST/无头连接器状态、`amd.tuning.read`（`simulated=false` 或 `unsupported`）与 `amd.tuning.write` 硬拒 `-32004`（零写入证明）及 `isgd_t` 0 AVC 审计记录。 |
| AMD RADV 计算基线 | 记录单/多 ICD 清单、`/dev/dri/renderD*` 权限与属组、`vram`（GiB/s，2³⁰）及 `interconnect`（GB/s，10⁹）在 `65536`/`65539` 下的 `backend=vulkan_hardware`、`completed_work`、`data_errors=0`、`stress cancel`、超时恢复、工作进程 `VmHWM`/`VmRSS`/`Threads` 与 Enforcing 审计原始记录（RDNA2/3/4、CDNA、APU 分别签收）。 |

记录可按“时间、设备、操作、请求值、回执、配置回读、独立观测、恢复值、结论”逐行保存。Xvfb／llvmpipe 的真实窗口和模拟器日志用于签收桌面渲染及协议；实体 GPU、真实显示负载、风扇 RPM 和 PSU 仍按本表分别签收。[桌面与模拟演示](USER-GUIDE.md)
