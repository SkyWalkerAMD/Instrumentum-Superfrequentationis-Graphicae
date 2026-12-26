# ISG v0.5.0 预发布说明（未发布／预发布筹备）

> **发布状态：Unreleased / Pre-release Prep（2026-12-26 JST）**
>
> - 当前**尚未**创建 `v0.5.0` Git 标签，**尚未**发布 `v0.5.0` GitHub Release。
> - 最新已发布正式版本仍为 **[v0.4.0](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/tag/v0.4.0)**（发布提交 `d1ff6b9b783dd977ac7f215d55495eef3990ee88` / `d1ff6b9`，发布日期 `2026-12-23`）。生产与常规下载请继续使用 [GitHub Releases](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases) 上的 `v0.4.0` 正式包。
> - 本预发布筹备基于 `main` 提交 `2b0857b60b47cdbb31a68b49e4ff35d276ff9192`（`2b0857b`）推进。此前在[发布后整改设计](V04-POST-RELEASE-REMEDIATION-DESIGN.md)中以 `v0.4.1 candidate` 拟定的第一阶段与第二阶段整改已统一整合至 `v0.5.0` 轨道；所有依赖实体 GPU 遥测基线的第三阶段（Stage 3）项继续保持显式门控未启用。

## 1. 已合入改动与 v0.5.0 预发布筹备总览

### 1.1 第一阶段：核心运行时、协议与安全对齐（`d1b8d62`）

- **协议校验与回读单一事实来源（`isg-protocol`）**：在 `DeviceCaps` 下沉共享 `matches_readback` 判定（`step == None` 严格要求 `diff == 0`，`step == Some(q)` 遵循半步长容差），供 `isg-nvml-hal`、`isgd` 与 `isgctl` 共用；新增向后兼容 `AcceptanceProfile`（`amd_v04`、`v04_readonly`）及 `AcceptanceReport.profile`（默认 NVIDIA 路径省略以维持 v0.3 线缆字节兼容）；加固 `StressStatus::validate`，当 `measurement` 非空而 `vram_gib_s` 与 `interconnect_gb_s` 同为 `null` 时仍拒绝零工作量／零字节、零时长或时间基准失配样本，同时保留 `termination_reason: null` 过渡窗与 `GpuObservation::validate` 非 `ok` 保留上次报告值的既有契约。
- **插件保留提供者黑名单（`isg-telemetry-bus` / `isgd`）**：将 `RESERVED_NATIVE_PROVIDERS` 扩展为全部 10 个原生提供者（`nvml`、`hid-psu`、`sim.nvml`、`sim.hid-psu`、`sim.tachometer`、`sim.scanner`、`sim.pcie`、`amdgpu-sysfs`、`sim-amdgpu`、`drm-sysfs`），采用 ASCII 大小写不敏感匹配并返回 `Permission`，新增跨 crate 守卫测试覆盖全部原生发射源。
- **NVIDIA 量化写回滚与测试夹具（`isg-nvml-hal` / `isgd`）**：新增 `plausible_quantized_change`（仅限 `PowerLimit`、`ClockOffset`、`TemperatureLimit`，显式排除 `Fan` 与 `LockedClocks`），修复实体 NVIDIA `step_* == None` 下 `trials.rs::recover()` 拒认已确认量化写入并导致脏值滞留与 `NeedsRecovery` 锁死的缺陷；在严格满足当前硬件读数等于前向回读、同 `boot_id`、合法范围及既有二次复读／Safeguard+／`enforced_power_limit` 护栏时恢复基线，并在 `step.detail` 追加 `forward_readback` 诊断（不改动 `StepReport` 线缆字段）；扩充 `public_nvml.c` 量化与外部修改夹具及单元／子进程测试。[NVIDIA 说明](V04-NVIDIA.md)
- **GPU 失联／换卡后压测查询与取消（`isgd` / `isgctl` / `isg-gui`）**：`isgd` 对 `stress.status` 与 `stress.cancel` 改为仅先核模式再按原始 `(run_id, binding)` 检索，完整保留掉卡或换卡后的 `device_lost` 终态证据与已完成工作量（`stress.start` 仍强制实时绑定核验）；`isgctl stress status|cancel` 新增 `--binding <JSON|@FILE|->`（可直接传 `--binding @job.json` 绕过实时枚举并经 `whoami` 校验模式），未传 `--binding` 时仅在非致命传感器／帧错下回落 `gpu.inventory` 并在 `-32005` 提示使用 `--binding @job.json`；`isg-gui` 允许已保留的运行句柄在设备失联未复验期间继续轮询至终态；新增客户端中途断连不取消运行任务的 IPC 与端到端测试。[计算工作进程](V04-COMPUTE-WORKER.md)
- **Vulkan 计时、尾批与自适应缓冲（`isg-compute-worker`）**：时间戳查询启用 `QUERY_FLAGS`（`TYPE_64 | WAIT`，保留 `NOT_READY` 防御回落）；改为跨批累加原始 `timestamp_ticks`（允许微小尾批如 3 字为 0 tick，单次终态 `ticks_to_ns` 转换仍要求总计时为正且任一无效批污染全局）；缓冲分配新增紧预算自适应折半收缩（`Unsupported` 立即中止；`Target::Software` 保持 65,536 批上限以维持软件自检双批契约）。
- **退出宽限、D-Bus 钉死与 `/run/isg-compute` 安全对齐（`isgd` / `isg-compute-worker`）**：新增共享 `crates/isgd/src/systemd_bus.rs`（校验系统总线套接字 `SO_PEERCRED` 为 PID 1 / UID 0，并将代理钉死于 `org.freedesktop.systemd1` 的 `OwnedUniqueName`），供 `plugins/manager.rs` 与 `stress_physical04.rs` 共用；收紧 `/run/isg-compute`（`0o700`）与 `worker.sock`（`0o600`，`0o7777` 掩码、`uid==0, gid==0`）及 `Hello` 握手 `gid` 校验；`stress_transport04.rs` 与 `stress_physical04.rs` 引入 `CLEAN_EXIT_GRACE`（2 秒）、单次 `org.freedesktop.DBus.Properties.GetAll` 服务退出三元组校验与 `ExitProbe::TransientBusError` 宽限重试／到期 fail-closed，工作进程退出前显式关闭流并等待看门狗线程，`RefUnit` 拒绝记录 `tracing::warn!`。
- **Vulkan 发现阶段零 AVC 诊断（`isg-compute-worker`）**：新增 `DeviceAccessProbe`（零 AVC `read_dir("/dev")` 检测 `nvidiactl` 与 `/dev/dri/renderD*` RW/`EACCES` 计数）与 `classify_vk_discovery`，将缺失 `/dev/nvidiactl`（NVIDIA）或无可读渲染节点（AMD）导致的发现阶段 `VK_ERROR_INITIALIZATION_FAILED` 映射为 `unsupported` 并输出脱敏 `stderr` 诊断，同时维持节点可读或设备创建阶段故障的 `worker_exit` 语义。

### 1.2 第二阶段：无条件 SELinux、打包卫生、多厂商 CLI 与 CI 盲区闭环（`d1b8d62`）

- **SELinux 策略 `module isg 1.3;`**（`packaging/selinux/isg.te`）：为 `isgd_t -> isg_compute_unit_t:service` 授予 `{ start status stop }` 支持 PID 1 `RefUnit` 保持（直接 `StartUnit` 在工作进程 `LISTEN_FDS=1`／`SO_PEERCRED` 校验中 fail-closed，`isg_compute_unit_t:file` 显式拒绝）；为 `isg_compute_t` 补充 `etc_t:lnk_file` 只读权限；为 `class dir` 与 `init_t -> isg_service_runtime:dir` 补充 `mounton`；`packaging/selinux/check-compute-policy.py` 同步校验 `service { start status stop }`、`etc_t`、`execmem` 拒绝及 7 类 `init_t` `mounton` 规则。[打包与验收](V04-PACKAGING.md)
- **systemd 单元卫生与可选 `video` 组模板**：`isg-compute@.service` 新增 `__GL_SHADER_DISK_CACHE=0` 与 `MemoryAccounting=yes`／`TasksAccounting=yes`／`CPUAccounting=yes`；核心包 `isg` 新增默认不启用的 `/usr/share/isg/compute-video-group.conf`（`0644`，不拆分新包、绝不向 `/etc/group` 添加 `video` 成员），配套 `scripts/test-installed-compute.py --allow-video-group`。
- **RPM `%pre`、DEB `postinst` 与 udev 对齐**：对齐 `packaging/rpm/isg.spec` `%pre`（保留 `Requires(pre): shadow-utils, glibc-common, coreutils` 兼容 EL8/9/10）与 `packaging/deb/postinst` 的本地 `files` 来源、重复 UID/GID、非登录 shell、密码锁定双检（兼容 EL8/9 `LK` 与 EL10/Debian `L`）及 `{isg-compute, render}` 补充组校验，新增 Rocky 容器负向测试 `scripts/test-rpm-pre-hygiene.sh`；更新 `packaging/udev/70-isg.rules` 同时标记 NVIDIA（`0x10de`）与 AMD（`0x1002`）的 `0x03*|0x12*` PCI 设备且不改权限。
- **多厂商 `isgctl accept --hardware`**：按 `gpu.inventory` 厂商路由（多卡与混插强制 `--device`，零 GPU 0 回落），NVIDIA 6 步路径升级为纯向下候选梯队（功率 `[1000, 5000, 10000] mW`、图形偏移 `[15, 30] MHz`），新增 AMD 7 步 `amd_v04`、5 步 `--readonly`（`v04_readonly`）及 `--stress-work <N>`。[实机验收手册](HARDWARE-ACCEPTANCE.md)
- **CI 盲区闭环与静态回归门禁**：将 `scripts/check-systemd-units.py` 与 `scripts/check-udev-rules.py` 接入 RPM `%check`、DEB 构建脚本与 CI，并在 CI 中运行 `scripts/check-shader.py --require-compiler`、`tests/test_check_*.py`、`udevadm verify`、非 root Lavapipe `software_readback_bit_error`、EL8 `isgd-scope-test` 集成测试（CI 专用产物，不进入发布资产）、root `isg-sim` 权限测试及 Rocky `test-rpm-pre-hygiene.sh`。

### 1.3 第二阶段后续测试修复（`47989fe`、`9de3da9`、`2b0857b`）

- `47989fe`：修正 `isg-gui` 交互测试中 `gpu_pending` 队列断言，避免误推进既有轮询状态。
- `9de3da9`：`scripts/test-installed-compute.py` 改为通过 `/proc/<pid>/mountinfo` 的 `major:minor` 设备号校验工作进程独立的私有 `/run` 超级块，消除不同发行版挂载源差异导致的误判。
- `2b0857b`：`scripts/test-installed-compute.py` 允许 systemd 252／255 在私有 `/run` 下挂载单元专属只读 `/systemd/propagate/<unit>`，同时保持对宿主 IPC 目录的严格遮蔽校验。

### 1.4 v0.5.0 预发布筹备改动

- **工作区与打包版本号推进**：`Cargo.toml`、`Cargo.lock` 全部 16 个内部 `isg*` workspace crate 与 `packaging/rpm/isg.spec` 回退宏由 `0.4.0` 推进至 `0.5.0`；**零外部 crate 变更**，`SOURCE_DATE_EPOCH=1796601600`、AppStream 元数据 `packaging/desktop/io.github.skywalkeramd.isg.metainfo.xml` 及 `licenses/` 全部第三方声明保持不变；RPM `%triggerprein -- isg < 0.4.0` 与 DEB `prerm` `lt '0.4.0~'` 触发边界保持不变。
- **分包与文件归属加固**：`scripts/check-package-split.py` 保留 `>= (0, 4)` 的计算工作进程与单元检查，并新增 `>= (0, 5)` 校验，确保 `/usr/share/isg/compute-video-group.conf` 仅作为普通文件存在于核心包 `isg` 且不存在于 `isg-gui`（同时兼容检查 `v0.4.0` 基线包）。
- **包审计、生命周期与四机演练参数化**：
  - `scripts/test-package-audit.py` 新增 `--candidate-version <VER>`（默认读取 `Cargo.toml`）与 `--baseline-version <VER>`（支持 `0.2.0`、`0.3.0`、`0.4.0` 等），参数化 `policy_state()` 并在 `--start-runtime` 持久化 `candidate_version`；`scripts/test-package-audit-rejections.py` 扩充 `0.4.0`／`0.5.0` 跨版本与变异拒绝矩阵。
  - 新增参数化演练脚本 `scripts/rehearse-release.py`（默认候选 `0.5.0`、基线 `0.4.0`，支持 `--baseline-version 0.3.0`、自定义 `--baseline-sha256`／`--old-ctl-sha256` 与 `--installed-scope-test-bin`），保留 `scripts/rehearse-v04.py` 作为固定 `0.4.0` 候选／`0.3.0` 基线的向后兼容封装，并新增离线合成夹具单元测试套件 `tests/test_rehearse_release.py`（已接入 CI `rust` 作业）。
  - `scripts/test-package.sh` 支持 `0.4.0` 基线升级及 `0.5.0 -> 0.4.0` 降级分支核验；`tests/v04_e2e.py` 在保留 `ISG_V03_CTL` 的同时新增可选 `ISG_V04_CTL` 历史客户端兼容用例。
- **CI 矩阵覆盖**：[CI 工作流](../.github/workflows/linux.yml) 全发行版主矩阵测试 `v0.4.0 -> 0.5.0 -> v0.4.0`，并在 Rocky 8 与 Ubuntu 24.04 保留 `v0.3.0 -> 0.5.0 -> v0.3.0` 的 `< 0.4.0` 降级触发回归；新增并行 `msrv` 作业（`Check MSRV 1.89.0 compatibility`，在 `ubuntu-24.04` 分别对无头工作区与 `isg-gui` 执行 `cargo +1.89.0 check --locked --offline` 并纳入 `assets.needs`，避免跨版本 `clippy` 告警漂移）；`rust` 静态门禁新增 `python3 -B tests/test_check_physical_gpu_receipt.py`；自托管 `full_rhel` 保持默认关闭（`default: false`）。
- **v0.4 全量 CLI、桌面视图、v2 录制回放、模拟 AMD 故障注入与官方回执校验器**：
  - **CLI 全量 v0.4 子命令**：`isgctl` 新增 `telemetry inventory`、`vf read|write` 与 `amd-tuning read|write`（均支持 `--sim` 与 `--binding <INPUT>`，并同步扩展 Bash／Zsh／Fish 补全、离线退出码 2 校验与 Unix 套接字线缆测试），保留旧版 `vf` 子命令与 `reset` 拒绝 `--sim` 的既有护栏。[命令行手册](V04-CLI.md)
  - **桌面 v0.4 扩展视图**：`isg-gui` 扩展四通道隔离的 `GpuScope` 状态与传输层，新增 **AMD tuning**（实体只读与管理员 `-32004` 写拒绝探测，模拟支持严格拒绝与 `--clamp` 差值展示）、**V/F curve** 内嵌 **Exact V/F table (v0.4)** 切换模式（默认保持 **Scalar planner (v0.3)** 完整不变）以及 **Acceptance**（支持在线按需触发 `v04_readonly`／`amd_v04`／NVIDIA 6 步流程与离线导入脱敏 `AcceptanceReport` JSON）。[桌面操作手册](V04-GUI.md)
  - **向后兼容的 v2 录制与离线回放**：`isgctl record start --format v2` 可显式启用 `RecordingLine` v2（默认仍为 v1 且线上省略 `"version"` 保持与 v0.3／v0.4 完全兼容），在同一单调时钟域记录多厂商 `gpu_observations` 与独立 `stress_status`，并在 CLI `record replay` 与 GUI **Replay**（保留 v1 提示横幅不变）提供离线回放与缺口标识。[GPU 与计算协议](V04-GPU-COMPUTE-SPEC.md)
  - **官方实体回执校验器与模拟 AMD 故障注入**：新增纯标准库 Python 3.6.8+ 校验脚本 [`scripts/check-physical-gpu-receipt.py`](../scripts/check-physical-gpu-receipt.py) 及 37 项单元／变异测试 [`tests/test_check_physical_gpu_receipt.py`](../tests/test_check_physical_gpu_receipt.py)（同步更新[实体 GPU 验收方案 §6.5](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md#65-回执模式与隐私泄漏自动门禁)）；在 `isgd --sim` 下通过 `sim-inject` 为 `0000:7e:00.0` 新增 `overdrive_clamp`、`read_unsupported`、`write_unsupported`、`device_loss`、`generation_change`、`reset` 等确定性模拟故障场景（物理 `amdgpu-sysfs` 保持完全只读）；`tests/v04_e2e.py` 新增对应三项端到端回归用例。
- **仍受实卡基线门控、未启用的第三阶段（Stage 3）项**：`isg_compute_tmp_t`、`proc_t`、`self:process setsched`、`SystemCallFilter=kcmp`、硬性 cgroup 资源配额（`MemoryHigh`／`MemoryMax`／`MemorySwapMax`／`TasksMax`／`CPUQuota`／`LimitNOFILE`）、物理模式 16 MiB 暂存 + 128 MiB `DEVICE_LOCAL` 显存工作集拆分、`StepReport.forward_readback` 网格探测以及可选专有 NVIDIA Vulkan 沙箱叠加层（Option B：`isg_nvidia_compute.pp`／`isg_compute_nv_t`）均等待实体 GPU 基线回执后再做启用或顺延决策。

### 1.5 v0.5.0 预发布遥测对等、客户端交互与 CI 门禁补齐

- **只读硬件传感器、OverDrive、`gpu_metrics` 与模拟器对等**：
  - `isg-nvml-hal`：补齐全部 9 项公开 `clock_reason_*` 位掩码（新增 `applications_clocks_setting`、`sync_boost`、`display_clock_setting`，严格按 `supported & mask != 0` 门控）；新增只读公开 `nvml.h`（535/570/590/620）观测与元数据（`sm`/`video` 频率与 `{graphics,sm,memory}/max_clock`、`memory_max`/`gpu_max`/`acoustic_*` 温限、`power_limit_{min,max,default}`、`total_energy_consumption`、`memory/bar1_{total,used,free}`、PCIe 链路代数/宽度与 `replay_counter`、只读 `vbios.version`/`vbios.read`）；扩充 `public_nvml.c`、`check_header.c` 与 `real_abi.rs`（多卡隔离、7 类 `FieldData` 联合体、`FieldTime` 回归、跨 535/570/620 量化回滚与分支 620 ECC 溢出校验）。[NVIDIA 说明](V04-NVIDIA.md)
  - `isg-amdgpu`：修正 `in0_input` 对 `in0_label`（`vddgfx` vs `vddnb`）的供电轨归属；新增只读 sysfs/hwmon/RAS 属性（`mem_info_vis_vram_{used,total}`、`mem_info_gtt_{used,total}`、`tempN_{crit,crit_hyst,emergency}`、`fan1_{min,max,enable}`、`pwm1_{min,max}`、`pp_dpm_{sclk,mclk,socclk,fclk}`、`power_dpm_force_performance_level`、`pcie_replay_count`、`ras/{umc,gfx,sdma}_err_count`、`ras/gpu_vram_bad_pages`）；实现零 `unsafe`、编译期布局证明的 8 组内核 `kgd_pp_interface.h` 只读 `gpu_metrics` 二进制解码器（`v1.3`–`v1.5`、`v2.1`–`v2.4`、`v3.0`，哨兵映射为 `unavailable`，未知版本保持 `unsupported`）；扩展 RDNA2/3/4 只读 OverDrive（`OD_MCLK`、`OD_SCLK_OFFSET`、`FAN_CURVE(temp)` 与 `gpu_od/fan_ctrl/*`）；将 `SimAmd::observe()` 扩充至 43 项读数（保持 `graphics_clock` 与 `fan_speed` 为 `unsupported`）并支持 33 项活跃指标及 `all`/`temperature` 的 `stale` 注入。[AMD 说明](V04-AMD.md)
  - `isg-sim`：补齐公开 NVML v0.4 遥测通道（9 项 `clock_reason_*`、GPU A 正常 / GPU B `unsupported` 的 ECC、编解码器、`memory/reserved`、`power_average_1s`/`power_instant`、`power_limit_{min,max,default}`、`gpu_max_temperature` 恒 `unavailable`、`fanN/driver_speed`、PCIe 链路状态，分支 `620` 移去 6 项旧式 `Gpc`/`Mem` 符号），并保证三卡模拟观测总帧体积安全低于 65,536 B `MAX_FRAME`；新增 `crates/isg-sim/tests/v04_parity.rs`。
  - `isgd`、`isg-compute-worker` 与 `isg-plugin-sdk`：修复 AMD GPU 维护模式永久锁死缺陷；将 `sim-amdgpu` 统一至会话单调时钟域；加固 `drm_display04`（`O_NOFOLLOW` 句柄、大小写无关厂商码、单调 `sample_seq`、`connector_dpms`/`connector_modes_count`/`connector_edid_present` 及 `--sim` 确定性模拟显示读数）；v2 录制在 `vf.write`/`amd.tuning.write` 后立即补采并记录单次 `1 -> 0` GPU 消失事件；修正 `stress_transport04` `reap()` 顺序（先完成 `UnrefUnit` 再通知清理）；`isg-compute-worker` 按 Vulkan 1.1 §17.5 依据计算队列族 `timestamp_valid_bits > 0` 与 `timestamp_period > 0.0` 判定时间戳，收紧 `WorkloadCheck::passed()`，并新增 6 项 `software_lavapipe_*` Mesa Lavapipe `#[ignore]` 测试（连同既有 `software_readback_bit_error` 共 7 项）；新增物理假 sysfs AMD IPC（`amd_physical.rs`）、跨三分支（535/570/620）量化回滚、IPC 帧边界/写互锁/非管理员拒写、`SCM_RIGHTS` FD 防泄漏及 `os.rs`/`isg-plugin-sdk` TOCTOU 单元测试。
- **CLI 与桌面交互补齐（`isg-telemetry-bus` / `isgctl` / `isg-gui`）**：
  - `isg-telemetry-bus`：新增 `reading_is_fresh`、`ReplaySummary`、`Replay::gap_positions()`、`observations_freshness_at()` 与 v2 `export_v2_json`／`export_v2_prometheus`（保持 v1 导出逐字节兼容，支持纯 AMD 零 `Frame` v2 录制导出），配套 `isg-protocol/tests/wire.rs` 与 `isg-config/tests/security_boundaries.rs` 边界测试。
  - `isgctl`：为 `sim-inject` 新增类型化 AMD 参数（`--amd-scenario`、`--amd-read-fault`/`--amd-write-fault`、`--amd-tuning-caps`、`--clear-faults`，保留 `--fault` 兼容）；新增只读 `watchdog-status --device <BDF>` 与 `profile status --device <BDF>`；`accept` 新增 `--stress-timeout-ms <MS>`；`telemetry gpu` 文本表新增 `TIME BASIS` 与 `SEQ` 列；`record replay --export json|prometheus` 支持 v2 多厂商与纯 AMD 导出，并扩展 Bash/Zsh/Fish 补全测试。[命令行手册](V04-CLI.md)
  - `isg-gui`：修复全局写（`record-*`/`plugin-register`）与 AMD `sim-inject` 在无 NVML 选卡时的传输层阻断且不清除 NVML 看门狗；**Replay** 新增在线 **Live recording**（v2/v1 格式切换、启停、状态计数与后台按页 **Download & open in Replay**，离线 `--replay` 自动隐藏）及 **Previous gap**／**Next gap**；**Simulator** 新增 **AMD simulator (0000:7e:00.0)**（6 项一键场景 + `Quick faults`，无 NVML 卡亦可用）；修复 `Exact V/F table (v0.4)` 下 `Ctrl+R`/`Ctrl+Enter` 快捷键泄漏、侧边栏 **Profiles**/**AMD tuning**/**V/F curve** 草稿红点（含纯 AMD 主机）及 9 项 `clock_reason_*` 归入 **Throttling**；补齐 **GPU observations** Status/Group 筛选栏、**Copy Run ID** + 回车查询、**AMD tuning**/**Exact V/F** **Copy JSON**、**Reset all to Base (0 MHz)**、**Acceptance** 原子 **Export JSON**、v0.4 顶栏徽标与 `Smoke` JSON `replay_version`/`replay_error`。[桌面操作手册](V04-GUI.md)
- **脚本、打包卫生、发布门禁与 CI 闭环**：
  - 新增 `scripts/test-deb-postinst-hygiene.sh`（对称覆盖 Ubuntu 22/24/26 DEB `DEBIAN/postinst` 账户卫生负向门禁）；`packaging/deb/build.sh` 新增 `packaging/desktop/check.py --installed-root` 对齐 RPM `%check`；加固 `scripts/check-systemd-units.py`（12 项标量加固项与 `--check-quotas` 单测）、`scripts/check-udev-rules.py`（`hidraw` 禁止 `RUN`/`GROUP`）与 `packaging/selinux/check-compute-policy.py`（`device_t`/`etc_t`/`udev_var_run_t` `:dir`，共 114 条规则）；修复 `scripts/test-package-audit.py` Python 3.12+ `utcfromtimestamp` 弃用告警；增强 `scripts/rehearse-release.py`（版本号严格校验、`--candidate-sha256` 清单校验及 DEB 安装前载荷预检）。
  - 加固 `.github/workflows/release-checks.py`（按最新尝试作用域校验 Actions 作业，避免单次临时重跑误锁死提交/标签，并严格拦截任何最新失败或非零注解）与 `.github/workflows/release.yml`（显式确认 `binutils`/`diffutils`）；新增 3 套离线 Python 单元／变异套件（`tests/test_installed_compute_unit.py`、`tests/test_package_split_and_archive.py`、`tests/test_release_checks.py`）。
  - `.github/workflows/linux.yml` 接入上述 3 套 Python 套件、7 项 Mesa Lavapipe 软件 Vulkan 回归、`simulator` 双身份（root 与非特权 `isg-admin`）`docs/examples/sim-v04.sh`、`gui-smoke` Xvfb `offline-v2-replay-x11-window` 及补全扩展校验、Ubuntu 22/24/26 `test-deb-postinst-hygiene.sh`、Ubuntu 24.04 `--systemd` 实机 `compute-video-group.conf` + `--allow-video-group` 往返核验，以及 `assets` 真实构建产物 `rehearse-release.py --preflight --candidate-sha256`（`0.4.0` 与 `0.3.0` 双基线）；`tests/v04_e2e.py` 扩展至 11 项基础用例（新增 `accept-amd-v04-and-monitor-readonly` 与 `cli-v05-typed-sim-status-and-v2-export`）。[打包与验收](V04-PACKAGING.md) · [测试说明](../tests/README.md)

## 2. 升级与回退路径及客户端兼容矩阵

### 2.1 `v0.4.0 -> v0.5.0 -> v0.4.0`

- **升级（`0.4.0 -> 0.5.0`）**：已安装 `isg-gui` 的主机须在同一包管理器事务中升级 `isg` 与 `isg-gui`。升级保留 `isg-admin` 组、`isg-compute` 账户及主组、`render` 组与 `/var/lib/isg`、`/var/lib/isg-sim`、`/etc/isg` 状态；RPM 将 SELinux 模块由 `isg 1.2` 升级至 `isg 1.3`；核心包新增默认不启用的 `/usr/share/isg/compute-video-group.conf`；活动中的 `isgd.service` 与 `isg-sim.service` 按原有活动状态重启并连带重启 `isg-compute.socket`。
- **回退（`0.5.0 -> 0.4.0`）**：目标 `0.4.0` **不会**触发 RPM `%triggerprein -- isg < 0.4.0` 或 DEB `prerm` `lt '0.4.0~'`，因此计算套接字 `isg-compute.socket` 与 `isg-compute@.service` 在事务期间保持存活；包事务仅移除 `/usr/share/isg/compute-video-group.conf`，RPM 侧 `0.4.0 %post` 恢复 SELinux `isg 1.2`（`1.2` 已包含全部 `isg_compute_*` 类型，不产生 `unlabeled_t`），并按原有活动状态重启 `isgd.service`／`isg-sim.service`。
- **手工 drop-in 清理提示**：若管理员在 `0.5.0` 期间曾将 `/usr/share/isg/compute-video-group.conf` 复制启用到 `/etc/systemd/system/isg-compute@.service.d/video-group.conf`，回退至 `0.4.0` 后包管理器不会删除 `/etc/systemd/system/` 下的管理员自定义文件；如不再需要，须手动移除该 drop-in 并执行 `systemctl daemon-reload`。

### 2.2 `v0.3.0 -> v0.5.0 -> v0.3.0`

- **升级（`0.3.0 -> 0.5.0`）**：按需创建 `render` 组与专用系统账户 `isg-compute`，安装 `/usr/libexec/isg/isg-compute-worker`、`isg-compute.socket`、`isg-compute@.service` 与默认不启用的 `/usr/share/isg/compute-video-group.conf`，RPM 加载 SELinux `isg 1.3`。
- **回退（`0.5.0 -> 0.3.0`）**：目标 `0.3.0` 触发 RPM `%triggerprein -- isg < 0.4.0` 与 DEB `prerm` `lt '0.4.0~'`，停止 `isg-compute.socket` 与运行中工作进程，包事务移除计算工作进程、计算单元与 `compute-video-group.conf` 并恢复 `0.3.0` 文件与策略。在运行中的生产主机手工降级至 `< 0.4.0` 时，仍须先执行先停机核验步骤再调用 `dnf`／`apt`（见[打包与验收](V04-PACKAGING.md)、[RPM 打包说明](../packaging/rpm/README.md)与[DEB 打包说明](../packaging/deb/README.md)）。

### 2.3 客户端与守护进程兼容矩阵

| 客户端版本 | 连接 `0.5.0`（预发布）`isgd` 兼容范围 | 自动化／演练覆盖方式 |
| --- | --- | --- |
| `0.1.0` / `0.2.0` | 兼容既有能力枚举、状态、监控、`watch` 与基础控制命令 | CI `tests/v03_e2e.py`（`ISGCTL_V01`／`ISGCTL_V02`）与 `tests/run-gui-e2e.sh` |
| `0.3.0` | 兼容既有控制、OC Scanner、v2 插件与 JSONL 录制；不支持 0.4+ 按设备绑定遥测与计算压测命令 | CI 与离线演练通过 `ISG_V03_CTL` 校验官方 SHA-256 `30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c` |
| `0.4.0` | 与 `0.5.0` 守护进程完全线缆兼容；支持 `whoami`、`probe-caps`、`status`、`telemetry gpu`、`stress start`／`status` 与 `accept --sim` 等 0.4 命令 | CI 与离线演练通过 `ISG_V04_CTL` 校验官方 SHA-256 `20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742` |
| `0.5.0`（预发布） | 完整能力；`telemetry inventory`、`vf read\|write`、`amd-tuning read\|write`、`watchdog-status`、`profile status`、类型化 `sim-inject --amd-scenario`/`--amd-{read,write}-fault`/`--amd-tuning-caps`/`--clear-faults`、`stress status\|cancel --binding <JSON\|@FILE\|->`、`accept --hardware` 的 `amd_v04`／`--readonly`（`v04_readonly`）／`--stress-work`／`--stress-timeout-ms` 及 v2 `record replay --export` 需 `0.5.0` CLI；GPU 失联／换卡后压测查询与取消、`record start --format v2` 录制、AMD 维护模式解锁与 `sim-amdgpu` 故障注入需同时运行 `0.5.0` `isgd` | 全量单元、E2E、桌面与包生命周期测试 |

## 3. 参数化离线演练与包审计脚本用法

### 3.1 `scripts/rehearse-release.py`（参数化四机离线演练）

[参数化演练脚本](../scripts/rehearse-release.py)支持在不修改脚本源码的前提下演练不同候选版本与基线版本组合。默认读取 `Cargo.toml` `[workspace.package].version` 作为 `--candidate-version`（当前为 `0.5.0`），默认 `--baseline-version` 为 `0.4.0`，默认暂存路径为 `/staging/v<candidate>/{bundle,rpm,deb}`、`/staging/v<baseline>` 与 `/var/tmp`（主目录参数为 `--release-dir` 与 `--work-dir`，同时接受 `--bundle-dir`／`--out-dir` 别名）。

脚本内置两组经核验的官方基线摘要：

- **`0.4.0` 基线**：官方 `SHA256SUMS` 摘要 `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9`，官方 `isgctl` 摘要 `20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742`（`--run` 提取后以 `ISG_V04_CTL` 传入 `tests/v04_e2e.py`）。
- **`0.3.0` 基线**：官方 `SHA256SUMS` 摘要 `90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`，官方 `isgctl` 摘要 `30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c`（`--run` 提取后以 `ISG_V03_CTL` 传入 `tests/v04_e2e.py`）。
- **其他自定义基线**：需同时提供 64 位十六进制 `--baseline-sha256 <HEX>` 与 `--old-ctl-sha256 <HEX>`。

```sh
# 1. 打印默认 v0.4.0 -> 0.5.0 -> v0.4.0 四机演练计划（只读，无需暂存文件）
python3 -B scripts/rehearse-release.py --plan

# 2. 打印 v0.3.0 -> 0.5.0 -> v0.3.0 降级触发回归计划，并附加 EL8 isgd scope 集成测试二进制
python3 -B scripts/rehearse-release.py --plan \
    --candidate-version 0.5.0 --baseline-version 0.3.0 \
    --installed-scope-test-bin /staging/v0.5.0/isgd-scope-test

# 3. 暂存机离线预检（支持 --target rocky8|rocky9|rocky10|ubuntu24.04、--candidate-sha256 与 --installed-scope-test-bin）
python3 -B scripts/rehearse-release.py --preflight \
    --candidate-version 0.5.0 --baseline-version 0.4.0 \
    --release-dir /staging/v0.5.0/bundle \
    --rpm-dir /staging/v0.5.0/rpm \
    --deb-dir /staging/v0.5.0/deb \
    --baseline-dir /staging/v0.4.0 \
    --candidate-sha256 /staging/v0.5.0/SHA256SUMS \
    --installed-scope-test-bin /staging/v0.5.0/isgd-scope-test

# 4. 在对应全新一次性虚拟机内以 root 执行（Rocky 使用 --enforcing，Ubuntu 24.04 使用 --systemd）
sudo python3 -B scripts/rehearse-release.py --run --target rocky8 \
    --candidate-version 0.5.0 --baseline-version 0.4.0 \
    --release-dir /staging/v0.5.0/bundle \
    --rpm-dir /staging/v0.5.0/rpm \
    --baseline-dir /staging/v0.4.0 \
    --work-dir /var/tmp \
    --installed-scope-test-bin /staging/v0.5.0/isgd-scope-test

# 5. 在全新一次性虚拟机内验证 v0.3.0 -> 0.5.0 -> v0.3.0（< 0.4.0 降级触发路径）
sudo python3 -B scripts/rehearse-release.py --run --target ubuntu24.04 \
    --candidate-version 0.5.0 --baseline-version 0.3.0 \
    --release-dir /staging/v0.5.0/bundle \
    --deb-dir /staging/v0.5.0/deb \
    --baseline-dir /staging/v0.3.0 \
    --work-dir /var/tmp
```

**暂存卫生提示**：`--preflight` 会校验基线 `SHA256SUMS`、基线包与 `--release-dir` 中五个 ELF 及 `BUILD-INFO` 的全部字节，并在传入 `--candidate-sha256 <PATH>` 时直接核对暂存候选 `0.5.0` RPM 与 DEB 整包摘要（未传时也会打印摘要供手工核对）；`--run` 同时在安装前校验 DEB 载荷中的 `isg-compute@.service` 与 `usr/share/isg/compute-video-group.conf`。严禁将 Ubuntu 22.04（`/lib` 布局）与 Ubuntu 24.04（`/usr/lib` 布局）DEB 混放，且仅可在无 ISG 历史残留、PID 1 为 booted systemd 的全新一次性 x86_64 虚拟机上运行 `--run`。

### 3.2 `scripts/rehearse-v04.py`（向后兼容封装）

[v0.4 兼容演练入口](../scripts/rehearse-v04.py)保持为固定 `--candidate-version 0.4.0` 与 `--baseline-version 0.3.0` 的薄封装，默认目录（`/staging/v0.4.0/{bundle,rpm,deb}`、`/staging/v0.3.0`）与锁文件（`/run/isg-v04-rehearsal.lock`）完全向后兼容，可继续按[四机最终产物复验手册](V04-FOUR-MACHINE-REVERIFICATION.md)直接复验已发布的 `v0.4.0`（`d1ff6b9`）资产：

```sh
python3 -B scripts/rehearse-v04.py --plan
python3 -B scripts/rehearse-v04.py --preflight \
    --release-dir /staging/v0.4.0/bundle --rpm-dir /staging/v0.4.0/rpm \
    --deb-dir /staging/v0.4.0/deb --baseline-dir /staging/v0.3.0
```

### 3.3 `scripts/test-package-audit.py` 与离线单测

[包审计脚本](../scripts/test-package-audit.py)新增 `--candidate-version <VER>`（默认读取 `Cargo.toml`）与 `--baseline-version <VER>`（支持 `0.2.0`、`0.3.0`、`0.4.0` 等），在 Enforcing 生命周期测试中由 `scripts/test-package.sh` 从待测包自动提取版本并传入；固定策略运行时窗口 `--start-runtime` 同样支持 `--candidate-version <VER>` 并将版本写入 `runtime-before-restart.json`，供 `--sample-runtime` 与 `--end-runtime` 一致校验。可在源码根目录离线运行以下单元测试套件验证参数化逻辑与拒绝门禁（详见[测试说明](../tests/README.md)与[脚本与构包说明](../scripts/README.md)）：

```sh
python3 -B scripts/test-package-audit-rejections.py
python3 -B tests/test_rehearse_release.py
python3 -B tests/test_installed_compute_unit.py
python3 -B tests/test_package_split_and_archive.py
python3 -B tests/test_release_checks.py
```

```sh
# 手工对抓取的 auditd 原始流执行指定版本的生命周期核验示例
python3 -B scripts/test-package-audit.py \
    --candidate-version 0.5.0 --baseline-version 0.4.0 \
    --lost-start 0 --lost-end 0 --receipt /tmp/lifecycle.json \
    "$start_marker" "$end_marker" < /tmp/raw-audit.log
```

## 4. 正式 v0.5.0 打标签与发布前强阻塞检查清单

在以下五项门禁**全部满足并留存可复核回执**之前，严禁为 `v0.5.0` 打标签或创建 GitHub Release：

1. **[待完成 / PENDING] `main` 托管 CI 全绿且 0 警告／0 注解**：[CI 工作流](../.github/workflows/linux.yml) 全量矩阵（含全部发行版 `v0.4.0 -> 0.5.0 -> v0.4.0`、Rocky 8 与 Ubuntu 24.04 `v0.3.0 -> 0.5.0 -> v0.3.0` 回归、并行 `msrv` `1.89.0` 兼容性检查、全部 Python 离线门禁与变异测试套件、7 项 Mesa Lavapipe 软件 Vulkan 回归、`gui-smoke` Xvfb `offline-v2-replay-x11-window`、`simulator` 双身份 `sim-v04.sh`、Ubuntu `test-deb-postinst-hygiene.sh` 与 Ubuntu 24.04 实机 `--allow-video-group` drop-in 往返、Rocky `test-rpm-pre-hygiene.sh`、`isgd-scope-test`、`isg-sim` root 测试，以及 `assets` 双基线 `rehearse-release.py --preflight --candidate-sha256`）与五个 ELF 双构建逐字节一致校验全部通过，且无新增编译告警或工作流注解。
2. **[待完成 / PENDING] 四机一次性 VM 离线矩阵复验回执**：在 Rocky Linux 8.10、Rocky Linux 9.9、Rocky Linux 10.3（SELinux Enforcing + `auditd`）与 Ubuntu 24.04（`--systemd`）全新一次性虚拟机上使用 `scripts/rehearse-release.py` 完成 `v0.4.0 -> 0.5.0 -> v0.4.0` 与 `v0.3.0 -> 0.5.0 -> v0.3.0` 离线演练，覆盖 SELinux `isg 1.3` `RefUnit` 保持、直接 `StartUnit` fail-closed 与 EL8 `isgd-scope-test`，且全窗口满足 `0 AVC / 0 USER_AVC / lost=[0,0]`。
3. **[待完成 / PENDING] 实体 NVIDIA 与 AMD GPU 基线与复测回执（`physical-gpu-receipt.v1`）**：依照[实体 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)，先在未修改的原版 `v0.4.0`（`d1ff6b9`）完成实卡基线采证，再部署 `v0.5.0` 候选包执行实卡复测，并通过 `python3 -B scripts/check-physical-gpu-receipt.py` 校验全部回执，确认 NVIDIA 量化回滚与阶梯试用、AMD `amd_v04` 7 步验收、Vulkan 计时与失联查询等修复均生效且维持 `0 AVC`。
4. **[待完成 / PENDING] 第三阶段（Stage 3）基线门控项签收决策（Go / Defer）**：依据上述实卡回执，逐项明确 `isg_compute_tmp_t`／`proc_t`／`self:process setsched`／`SystemCallFilter=kcmp`、硬性 cgroup 资源上限、16 MiB + 128 MiB 物理工作集拆分、`StepReport.forward_readback` 网格探测与可选专有 NVIDIA Option B（`isg_nvidia_compute.pp`／`isg_compute_nv_t`）是纳入 `v0.5.0` 还是顺延至后续版本。
5. **[待完成 / PENDING] 正式切版收口与发布校验**：上述 4 项全部签收后，方可将[版本变更](../CHANGELOG.md)转为正式版记录、将根目录 `README.md` 与[使用手册](USER-GUIDE.md)中的发布包下载示例切换至 `0.5.0`、补齐 `v0.5.0` 交接与净室审计文档，并经[发布工作流](../.github/workflows/release.yml)校验 `main` 与标签 `v0.5.0` 五个 ELF 逐字节一致后正式发布。
