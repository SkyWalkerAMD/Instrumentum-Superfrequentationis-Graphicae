# 版本变更

## 0.5.0 (Unreleased / Pre-release Prep — 2026-12-26 JST)

`v0.5.0` 当前处于**预发布筹备阶段（尚未打标签、尚未创建 GitHub Release）**，最新已发布正式版本仍为 `v0.4.0`（`d1ff6b9`）。本分支在 `v0.4.0` 基线上落地发布后第一阶段（核心运行时、协议与安全对齐）、第二阶段（无条件 SELinux、打包卫生、多厂商 CLI 与 CI 盲区闭环）、发布后测试加固以及 `v0.5.0` 版本与打包演练参数化筹备，并同步更新操作与架构文档；所有依赖实卡遥测基线的第三阶段项均保持显式门控未启用。完整变更范围、升级回退矩阵与打标签前五项阻塞门禁见[0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)。

### 运行时、协议与安全对齐（Stage 1）

- **协议校验与回读单一事实来源（`isg-protocol`）**：在 `DeviceCaps` 下沉共享 `matches_readback` 判定（`step == None` 保持严格 `diff == 0`，`step == Some(q)` 遵循半步长容差，供 `isg-nvml-hal`、`isgd` 与 `isgctl` 共用）；新增向后兼容 `AcceptanceProfile`（`amd_v04`、`v04_readonly`）及 `AcceptanceReport.profile`（默认 NVIDIA 路径省略以维持 v0.3 线缆字节兼容）；加固 `StressStatus::validate`，当 `measurement` 非空时即便 `vram_gib_s` 与 `interconnect_gb_s` 同时为 `null`，仍拒绝零工作量／零字节、零时长或时间基准失配的异常样本（同时保留 `termination_reason: null` 过渡窗与 `GpuObservation::validate` 非 `ok` 保留上次报告值的既有契约）。
- **插件保留提供者黑名单（`isg-telemetry-bus` / `isgd`）**：将 `RESERVED_NATIVE_PROVIDERS` 扩展为全部 10 个原生提供者（`nvml`、`hid-psu`、`sim.nvml`、`sim.hid-psu`、`sim.tachometer`、`sim.scanner`、`sim.pcie`、`amdgpu-sysfs`、`sim-amdgpu`、`drm-sysfs`）并采用 ASCII 大小写不敏感匹配返回 `Permission`，新增跨 crate 守卫测试覆盖全部原生发射源。
- **NVIDIA 量化写回滚与测试夹具（`isg-nvml-hal` / `isgd`）**：新增 `plausible_quantized_change`（仅限 `PowerLimit`、`ClockOffset`、`TemperatureLimit`，显式排除 `Fan` 与 `LockedClocks`），修复物理 NVIDIA `step_* == None` 下 `trials.rs::recover()` 拒绝认领已确认量化写入并导致脏值滞留与 `NeedsRecovery` 锁死的缺陷；在严格满足当前硬件读数等于前向回读、同 `boot_id`、合法范围以及既有二次复读／Safeguard+／`enforced_power_limit` 护栏下恢复基线，并在 `step.detail` 追加 `forward_readback` 诊断（不改动 `StepReport` 线缆字段）；扩充 `public_nvml.c` 量化与外部修改夹具及跨驱动分支单元／子进程测试。[NVIDIA 说明](docs/V04-NVIDIA.md)
- **GPU 失联／换卡后压测查询与取消（`isgd` / `isgctl` / `isg-gui`）**：`isgd` 对 `stress.status` 与 `stress.cancel` 改为仅先核模式再按原始 `(run_id, binding)` 检索，保留掉卡或换卡后的 `device_lost` 终态证据与已完成工作量（`stress.start` 仍强制实时绑定核验）；`isgctl stress status|cancel` 新增 `--binding <JSON|@FILE|->`（可直接传 `--binding @job.json` 绕过实时枚举并经 `whoami` 校验模式），未传 `--binding` 时仅在非致命传感器／帧错下回落 `gpu.inventory` 并在 `-32005` 提示使用 `--binding @job.json`；`isg-gui` 允许已保留的运行句柄在设备失联未复验期间继续轮询至终态；新增客户端中途断连不取消运行任务的 IPC 与 E2E 测试。[工作进程说明](docs/V04-COMPUTE-WORKER.md)
- **Vulkan 计时、尾批与自适应缓冲（`isg-compute-worker`）**：时间戳查询启用 `QUERY_FLAGS`（`TYPE_64 | WAIT`，保留 `NOT_READY` 防御回落）；改为跨批累加原始 `timestamp_ticks`（允许微小尾批如 3 字为 0 tick，单次终态 `ticks_to_ns` 转换仍要求总计时为正且任一无效批污染全局）；为缓冲分配加入紧预算自适应折半收缩（`Unsupported` 立即中止；`Target::Software` 保持 65,536 批上限以维持软件自检双批契约）。
- **退出宽限、D-Bus 钉死与 `/run/isg-compute` 安全对齐（`isgd` / `isg-compute-worker`）**：新增共享 `crates/isgd/src/systemd_bus.rs`（校验系统总线套接字 `SO_PEERCRED` 为 PID 1 / UID 0，并将所有代理钉死于 `org.freedesktop.systemd1` 的 `OwnedUniqueName`），供 `plugins/manager.rs` 与 `stress_physical04.rs` 共用；收紧 `/run/isg-compute`（`0o700`）与 `worker.sock`（`0o600`，`0o7777` 掩码、`uid==0, gid==0`）及 `Hello` 握手 `gid` 校验；`stress_transport04.rs` 与 `stress_physical04.rs` 引入 `CLEAN_EXIT_GRACE`（2 秒）、单次 `org.freedesktop.DBus.Properties.GetAll` 服务退出三元组校验（`parse_service_exit_ok`）与 `ExitProbe::TransientBusError` 宽限重试／到期 fail-closed，工作进程退出前显式关闭流并 join 看门狗线程，`RefUnit` 拒绝显式记录 `tracing::warn!`。
- **Vulkan 发现阶段零 AVC 诊断（`isg-compute-worker`）**：新增 `DeviceAccessProbe`（零 AVC `read_dir("/dev")` 检测 `nvidiactl` 与 `/dev/dri/renderD*` RW/`EACCES` 计数）与 `classify_vk_discovery`，将缺失 `/dev/nvidiactl`（NVIDIA）或无可读渲染节点（AMD）导致的发现阶段 `VK_ERROR_INITIALIZATION_FAILED` 准确映射为 `unsupported` 并输出脱敏 `stderr` 诊断，同时维持节点可读或设备创建阶段故障的 `worker_exit` 语义。

### SELinux、systemd、打包、CLI 与 CI 闭环（Stage 2）

- **SELinux 策略升级至 `module isg 1.3;`**：为 `isgd_t -> isg_compute_unit_t:service` 补充 `start` 以支持 PID 1 `RefUnit` 引用保持（直接 `StartUnit` 在工作进程侧 fail-closed，且显式断言拒绝 `isg_compute_unit_t:file`）；为 `isg_compute_t` 补充 `etc_t:lnk_file` 只读权限；在 `class dir` 与 `init_t -> isg_service_runtime:dir` 补充 `mounton`；`packaging/selinux/check-compute-policy.py` 同步校验 `service { start status stop }`、`etc_t`、`execmem` 拒绝及 7 类 `init_t` `mounton` 规则。[打包与策略说明](docs/V04-PACKAGING.md)
- **systemd 单元卫生与可选 `video` 组兼容**：`isg-compute@.service` 新增 `__GL_SHADER_DISK_CACHE=0` 与 `MemoryAccounting=yes`／`TasksAccounting=yes`／`CPUAccounting=yes` 记账准备项；核心包 `isg` 新增默认不启用的 `/usr/share/isg/compute-video-group.conf`（`0644`，不拆分新包、绝不向 `/etc/group` 添加 `video` 成员），配套 `scripts/test-installed-compute.py --allow-video-group` 验证。
- **RPM `%pre`、DEB `postinst` 与 udev 对齐**：对齐 `packaging/rpm/isg.spec` `%pre`（保持 `Requires(pre): shadow-utils, glibc-common, coreutils` 兼容 EL8/9/10）与 `packaging/deb/postinst` 的本地 `files` 来源、重复 UID/GID、非登录 shell、密码锁定双检（兼容 EL8/9 `LK` 与 EL10/Debian `L`）及 `{isg-compute, render}` 补充组校验，新增 Rocky 容器负向脚本 `scripts/test-rpm-pre-hygiene.sh`；更新 `packaging/udev/70-isg.rules` 同时标记 NVIDIA（`0x10de`）与 AMD（`0x1002`）的 `0x03*|0x12*` PCI 设备且不改权限。
- **多厂商 `isgctl accept --hardware` 与 NVIDIA 阶梯试用**：`isgctl accept` 通过 `gpu.inventory` 按厂商分发（多卡与混插强制 `--device`，零 GPU 0 回落，保留 v0.3 `-32601` 兼容与 `accept --sim` 默认输出格式），新增 AMD 7 步 `amd_v04` 流程、`--readonly` 5 步 `v04_readonly` 模式与 `--stress-work <N>`；NVIDIA 6 步路径升级为有界纯向下候选梯队（功率 `[1000, 5000, 10000] mW`、图形偏移 `[15, 30] MHz`）、接受 `"verified: ..."` `power.write` 状态、贯通候选 `transaction_id` 并以 `DeviceCaps::matches_readback` 核对独立快照。[实机验收手册](docs/HARDWARE-ACCEPTANCE.md)
- **CI 盲区闭环与静态回归门禁**：新增三项静态回归门禁与变异测试套件——将 `scripts/check-systemd-units.py` 与 `scripts/check-udev-rules.py` 同时接入 RPM `%check`、DEB 构建脚本与 CI，并在 CI 中运行 `scripts/check-shader.py --require-compiler`、`tests/test_check_*.py` 变异测试套件与 `udevadm verify`；扩充 `scripts/test-installed-compute.py`（`mountinfo`、`ns/{mnt,net}`、`dev/dri/card0`/`dev/video0`/`dev/fb0` 隐匿核验、`RefUnit` 保持与直接 `StartUnit` fail-closed）；在 CI 接入非 root `software_readback_bit_error`、EL8 测试二进制驱动的 `packaged_scope_confirms_clean_exit_without_dispatching_gpu_work`（CI 专用产物，不进入发布资产）、`isg-sim` root 权限测试（由静默空跑改为显式 `#[ignore]` + root 断言并在 CI 以 `sudo` 执行）及 Rocky `test-rpm-pre-hygiene.sh`。

### v0.5.0 预发布筹备、参数化演练与测试加固

- **第二阶段后续测试加固（`47989fe`、`9de3da9`、`2b0857b`）**：修正 `isg-gui` 交互测试中 `gpu_pending` 队列断言，避免误推进既有轮询状态；`scripts/test-installed-compute.py` 改为通过 `mountinfo` 的 `major:minor` 设备号核验独立私有 `/run` 超级块，并放行 systemd 252／255 注入的只读 `/systemd/propagate/<unit>` 传播挂载。
- **工作区与打包版本推进至 `0.5.0`**：将 `Cargo.toml`、`Cargo.lock` 全部 16 个内部 `isg*` workspace crate 与 `packaging/rpm/isg.spec` 回退宏推进至 `0.5.0`（零外部 crate 变更，`SOURCE_DATE_EPOCH=1796601600`、AppStream 元数据 `io.github.skywalkeramd.isg.metainfo.xml` 及 `licenses/` 声明均保持不变，且保留 RPM `%triggerprein -- isg < 0.4.0` 与 DEB `prerm` `lt '0.4.0~'` 触发边界）；`scripts/check-package-split.py` 新增 `>= (0, 5)` 校验，确保 `/usr/share/isg/compute-video-group.conf` 为核心包 `isg` 内的普通文件且不存在于 `isg-gui`。
- **包审计、生命周期与四机离线演练脚本参数化**：`scripts/test-package-audit.py` 新增 `--candidate-version`（默认读取 `Cargo.toml`）与 `--baseline-version` 参数，修复 `policy_state` 硬编码并将候选版本持久化至运行时状态文件，同步扩充 `scripts/test-package-audit-rejections.py` 跨版本与变异用例；新增参数化离线演练入口 `scripts/rehearse-release.py`（默认候选 `0.5.0`、基线 `0.4.0`，支持 `--baseline-version 0.3.0`、自定义 `--baseline-sha256`／`--old-ctl-sha256` 与 `--installed-scope-test-bin`），同时保留 `scripts/rehearse-v04.py` 作为固定 `0.4.0` 候选／`0.3.0` 基线的向后兼容封装，并新增离线单元测试套件 `tests/test_rehearse_release.py`；`scripts/test-package.sh` 新增 `0.4.0` 基线支持及 `0.5.0 -> 0.4.0` 降级保留计算单元、清除 `compute-video-group.conf` 的核验分支；`tests/v04_e2e.py` 在保留 `ISG_V03_CTL` 的同时新增可选 `ISG_V04_CTL` 历史客户端兼容用例。
- **CI 矩阵升级与预发布门禁**：`.github/workflows/linux.yml` 接入 `tests/test_check_physical_gpu_receipt.py`、`tests/test_rehearse_release.py` 与已发布 `v0.4.0` 基线包及客户端，全发行版主矩阵覆盖 `v0.4.0 -> 0.5.0 -> v0.4.0`，并在 Rocky 8 与 Ubuntu 24.04 保留 `v0.3.0 -> 0.5.0 -> v0.3.0` 的 `< 0.4.0` 降级触发回归；新增并行 `msrv` 作业（`Check MSRV 1.89.0 compatibility`，分别对无头工作区与 `isg-gui` 运行 `cargo +1.89.0 check --locked --offline` 并纳入 `assets.needs`）；新增[0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)，明确正式打 `v0.5.0` 标签前的五项发布阻塞条件。
- **全量 v0.4 CLI 子命令与端到端回归（`isgctl` / `tests/v04_e2e.py`）**：补齐全部 9 项 v0.4 RPC 的 CLI 入口，新增 `isgctl [--sim] telemetry inventory`、`vf read|write`（`--domain`、`--table`、`--point`／`--points` 与未缓存回读核验）与 `amd-tuning read|write`（纯参数、`--tuning` 覆写、严格拒绝与 `--clamp` 钳位），全系支持 `--binding <INPUT>` 并保留旧版 `vf` 子命令与 `reset` 拒绝 `--sim` 的护栏及补全兼容。[命令行手册](docs/V04-CLI.md)
- **桌面 v0.4 调参、精确 V/F 表与多厂商验机视图（`isg-gui`）**：引入四通道隔离的 `GpuScope` 状态与写前绑定复核传输层，新增侧边栏 **AMD tuning**（实体只读展示与管理员 `-32004` 写拒绝探测，模拟支持严格拒绝与 `--clamp` 差异对比）、**V/F curve** 内嵌 **Exact V/F table (v0.4)** 切换（默认保持 **Scalar planner (v0.3)** 完整不变，展示 `cached`／`cache_age_ms`／`sampled_at_ns` 与模拟稀疏暂存）及 **Acceptance**（在线按需驱动 `v04_readonly`／`amd_v04`／NVIDIA 6 步流程，离线／在线查阅并复制脱敏 `AcceptanceReport` JSON）。[桌面操作手册](docs/V04-GUI.md)
- **向后兼容的 v2 JSONL 录制与离线回放（`isg-protocol` / `isg-telemetry-bus` / `isgd` / `isgctl` / `isg-gui`）**：`record-start` 保持默认 `v1`（线上省略 `"version"`，与 v0.3／v0.4 完全兼容，v1 录制期间静默忽略 v2 事件且零丢帧），并新增显式 `isgctl record start --format v2` 选项，在 `ipc::worker` 单一单调时钟域记录多厂商 `gpu_observations` 与独立 `stress_status`（停录前刷新队列，轮转生成匹配版本的 `gap` 标记）；拒绝混用 v1／v2 的录制文件；CLI `record replay` 与 GUI **Replay**（保留 v1 提示横幅不变）均支持离线呈现多厂商观测、独立压测进度与终态、`VRAM (GiB/s)`／`INTERCONNECT (GB/s)` 单位隔离及 `gap_after` 缺口告警。[GPU 与计算协议](docs/V04-GPU-COMPUTE-SPEC.md)
- **官方实体回执校验器与模拟 AMD 故障注入（`scripts/` / `isg-protocol` / `isg-amdgpu` / `isg-sim` / `isgd`）**：新增纯标准库 Python 3.6.8+ 校验脚本 [`scripts/check-physical-gpu-receipt.py`](scripts/check-physical-gpu-receipt.py) 与 37 项单元／变异回归套件 [`tests/test_check_physical_gpu_receipt.py`](tests/test_check_physical_gpu_receipt.py)（同步接入 CI 静态门禁并更新[实体 GPU 验收方案 §6.5](docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md#65-回执模式与隐私泄漏自动门禁)）；在 `isgd --sim` 下通过 `sim-inject` 为 `0000:7e:00.0` 新增 `overdrive_clamp`、`read_unsupported`、`write_unsupported`、`device_loss`、`generation_change`、`reset` 等确定性模拟故障场景（物理 `amdgpu-sysfs` 保持完全只读）；`tests/v04_e2e.py` 新增 `cli-v04-inventory-and-tuning`、`v2-recording-and-offline-replay` 与 `sim-amdgpu-faults` 三项端到端用例。[AMD 说明](docs/V04-AMD.md) · [测试说明](tests/README.md)

### 仍受实卡基线遥测门控、未在本分支启用的后续阶段项（Stage 3）

- **`isg_compute_t` / seccomp 基线门控项**：`isg_compute_tmp_t` 私有临时类型、`proc_t` 只读放行、`self:process setsched` 与 `~@debug` 之后的 `SystemCallFilter=kcmp` 均待原版 `v0.4.0` 实卡 Enforcing `ausearch` 审计回执确认最小集合后再择项启用。
- **工作进程硬性 cgroup 资源上限**：`MemoryHigh`、`MemoryMax`、`MemorySwapMax=0`、`TasksMax`、`CPUQuota`、`LimitNOFILE` 待实卡 RADV/ACO、APU 与多核工作站峰值 `memory.peak`／`pids.peak`／`cpu.stat` 采样标定后启用。
- **物理大工作集拆分与 NVIDIA 可选扩展**：物理模式 16 MiB 暂存 + 128 MiB `DEVICE_LOCAL` 显存工作集拆分（与 `MemoryMax` 协同标定）、`StepReport.forward_readback` 类型化网格探测（仅当实卡基线发现非标准分数步长 VBIOS 时启用），以及可选专有 NVIDIA Vulkan 沙箱叠加层（Option B：`isg_nvidia_compute.pp`、`isg_compute_nv_t` 与 `compute-nvidia-proprietary.conf`，待实卡跟踪确认 `/dev/nvidia-uvm` 精确审计 ioctl 集合与 MDWE/`execmem` 需求后决定）。

### 前序文档、审计与规划记录（2026-12-25 JST）

- 文档同步与纠偏：移除 `README.md`、`CHANGELOG.md`、`docs/V04-PACKAGING.md` 与 `scripts/README.md` 中残留的候选版表述；将安装命令、升级基线（含手动降级回 `0.3.0` 前先停 `isg-compute.socket` 提示）、无头四包构建示例、五件发布 ELF 数量及无卡演示（`sim-v04.sh`、`isg-admin` 与 `umask 022` 要求）更新为 `0.4.0` 正式口径；修正 `docs/V04-AMD.md` 中关于实体 `amd.tuning.read` 与实际只读实现相冲突的描述；清理 `packaging/rpm/README.md` 的临时构建输出路径示例，并补齐各文档交叉链接。
- 新增 `v0.4.0` 交接与净室审计记录：核对 `v0.4.0`（`d1ff6b9`）源码归档（378 文件、16 个 workspace crate、唯一非 UTF-8 文件 `stress.spv` 为无调试信息的 SPIR-V 1.3 编译产物）及第三方许可声明，并明确区分三类验证范围（托管 CI 已通过的正式提交 `d1ff6b9`、修复前候选提交 `42792ff` 的本地四机矩阵，以及尚未执行的实体 GPU 验收）。[0.4 交接与净室审计](docs/audits/10-v04-handoff-and-cleanroom-audit.md)
- 新增四机最终产物复验手册：面向一次性虚拟机上的 Rocky Linux 8／9／10（SELinux Enforcing + `auditd`）与 Ubuntu 24.04，固化 `v0.4.0`（`d1ff6b9`）正式发布件 SHA-256 校验、离线依赖清单、审计窗口判定标准与回执归档步骤（四机最终产物实机复验尚未执行）。[0.4 四机最终产物复验](docs/V04-FOUR-MACHINE-REVERIFICATION.md)
- 新增实体 NVIDIA 与 AMD GPU 验收方案（先基线采证、后代码整改）：在未修改 `v0.4.0` 代码的基线上，按只读遥测、受控计算基线采证、以及持卡者授权与回退保护下的可逆写入顺序组织验收，并定义脱敏的标准化回执格式 `physical-gpu-receipt.v1`（实体 GPU 现场测试尚未执行）。[0.4 实体 GPU 验收方案](docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)
- 新增发布后问题整改设计：系统梳理各阶段修复与变异测试方案，涵盖 SELinux `RefUnit` 与 `isg_compute_t` Vulkan ICD 策略边界、实体 NVIDIA `RealGpu` 缺失量化步长（`step=None`）引发的 `trials.rs` 回滚拒收问题、NVIDIA 专有 Vulkan ICD 沙箱与工作进程资源配额、GPU 失联后压测状态查询及 Vulkan 计时／尾批／退出宽限边界、以及 AMD 实机 `accept` 自动化、安全校验对齐与 CI 覆盖补齐。[0.4 发布后整改设计](docs/V04-POST-RELEASE-REMEDIATION-DESIGN.md)

## 0.4.0 (2026-12-23)

- 增加按设备绑定的 GPU 遥测。每块卡使用 PCI 地址和实例代次，能取得 UUID 时也核对 UUID。NVML、amdgpu 与 DRM 连接器各自提供读数、单位、有效性和采集时间。多卡响应超过 64 KiB 时，CLI 按设备清单逐卡读取并核验绑定。[NVIDIA](docs/V04-NVIDIA.md) · [AMD](docs/V04-AMD.md)
- 增加独立计算压测进程。任务按运行 ID 查询或取消，保留已完成工作量、数据差异及终止原因。只有已验证工作量达到请求下限、正常完成且零差异的任务才通过。显存和互联吞吐分别以 GiB/s 和 GB/s 表示。
- NVIDIA 当前曲线的短期缓存区分设备与代次，支持写入的后端在提交后立即失效。AMD 的频率限制、电压偏移和五点风扇模型使用独立的范围及校验规则。
- CLI 和桌面可按 GPU 跟踪压测进度、终止原因与已完成工作量。核心软件包包含独立工作进程和受限的 systemd 模板。[命令行用法](docs/V04-CLI.md) · [桌面操作](docs/V04-GUI.md) · [打包与验收](docs/V04-PACKAGING.md)
- 2026-12-23 正式发布 `v0.4.0`（发布提交 `d1ff6b9`）。发行流程在 Rocky Linux 8 断网构建并通过双构建逐字节核对五个 ELF（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`），生成两份 EL8 RPM、六份 Ubuntu 22.04／24.04／26.04 DEB、源码归档及 `SHA256SUMS`，核心工作进程模板 `isg-compute@.service` 通过 `InaccessiblePaths` 遮蔽四个宿主套接字目录。实体 NVIDIA／AMD GPU 现场验收仍待持卡主机执行。[v0.4.0 发布件](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/tag/v0.4.0)

## 0.3.0

- 新增四锚点 OC Scanner。它从曲线回读测量频率量子，逐点施加负载，失稳时回退四个量子，再插值并单独测试整条候选曲线。`scan status` 返回进度、置信度和基线恢复读回。受 Safeguard+ 保护的扫描在服务意外中断后可先收紧功率帽再恢复曲线。桌面可比较候选并导入 V/F 草稿，显式试用由看门狗监管。公开硬件后端缺少必要能力时返回 `unsupported`。[扫描手册与合成算例](docs/OC-SCANNER.md)
- 新增 `isg-plugin-sdk`、本机 Unix 套接字遥测协议 v2，以及处理被动 HID 输入报告的参考提供者。采集时间、TTL 与 `stale` 随每个源发布。实体 HID 授权要求 Ubuntu 和 EL 的 systemd 单元只读绑定指定节点，并通过内核系统调用过滤阻止 `ioctl` 等设备控制。守护进程在激活前核查有效配置。模拟器可生成正常、单针过流、六针不均或失联合成帧，无需授权 HID 节点。0.2 的 v1 插件继续使用原协议。[插件开发与离线帧验证](docs/PLUGINS.md)
- 新增 `isgctl accept --sim` 和 `--hardware`。验机核对实际连接、所选设备能力、基线、试用后的设置回读、看门狗到期恢复和外部风扇归属。输出仅含固定步骤、结论与原因码。实体 NVIDIA 显卡及数字电源的签收需由持卡者现场完成。[逐项验机表](docs/HARDWARE-ACCEPTANCE.md)
- 守护进程支持有时限、容量上限及丢帧记录的 JSONL 录制。CLI 和桌面均可离线查看遥测、扫描及 Safeguard+ 时间线。实时桌面可由会话 D-Bus 通知应急功率、看门狗即将到期和扫描终态。[录制、回放与桌面提示](docs/USER-GUIDE.md#录制与离线回放)
- 0.3 沿用无头 `isg` 和单独的 `isg-gui` 包。正式构建将 GUI 生成的 GL 绑定路径映射到固定路径，发布门禁逐件比较 `isgd`、`isgctl`、`isg-sim` 和 `isg-gui` 的两次构建摘要，并检查 GLIBC 与 CPU 基线。[0.2.0 升级步骤](README.md#安装与升级) · [构建约定](docs/V03-SCANNER-PLUGINS-SPEC.md#可复现发布)
- 0.3 核心 RPM 的主 SELinux 策略支持系统默认 NSS 查询。另附默认不加载的 `isg_v02_nss.pp`，供管理员在升级过程中仍需运行原版 0.2、或有意回退至 0.2 时使用。[EL 升级与回退](docs/USER-GUIDE.md#el-的-nss-兼容策略)

## 0.2.0

- 新增普通用户运行的 `isg-gui`。X11 和 Wayland 共用 Glow 渲染器与同一守护进程。桌面支持选卡、只读会话、后台重连、逐来源的遥测历史和事务倒计时。
- 主控台根据设备能力显示调节范围。V/F 编辑器支持 256 点目标草稿、区间编辑、锁点、服务端预测、最大与 RMS 误差。逐扇编辑器显示当前所有者、温度／占空比、迟滞和归还固件的状态。
- 供电保护视图按连接器显示六路电流、时效、固件告警、保护功率和事件确认。配置槽位支持按 BDF 和 UUID 核验的导入、导出、试用与启动选择。
- `isgctl` 新增 `whoami`、`watch --live`、V/F 预览与文件导入／导出、风扇离线编辑与预览、告警确认、模拟场景及 Bash／Zsh／Fish 补全。0.1 命令的 JSON 结果与默认 watch 的逐行输出继续适用。[操作示例](docs/USER-GUIDE.md)
- 添加六种通过 `isgd --sim` 执行的场景，分别覆盖温度升降、逐针电流不平衡、陈旧遥测、试用到期、外部手动风扇及驱动能力变化。[新增 RPC 和交互约定](docs/V02-CLI-GUI-SPEC.md)
- 保留无头包 `isg`，新增精确依赖同版核心的 `isg-gui`。发行流程在 Rocky 8 断网构建四个 ELF，验证 x86-64-v2 和 GLIBC_2.28 基线，生成两份 RPM、各目标 Ubuntu 的两份 DEB、源码归档及校验清单。
- CI 加入无显示器的交互测试和普通用户连接真实模拟服务的 Xvfb／Mesa 软件渲染。软件包测试从原版 v0.1.0 发布件升级，并核对卸载与持久状态。完整 RHEL Enforcing 主机和实体硬件分别保留独立验收记录。[CI 工作流](.github/workflows/linux.yml) · [硬件验收](docs/HARDWARE-ACCEPTANCE.md)

## 0.1.0

提供无头守护进程、命令行客户端和独立模拟器，支持能力枚举、遥测、风扇和 V/F 控制、带看门狗的配置试用与供电保护。发行件包括核心 RPM、Ubuntu 22.04／24.04／26.04 核心 DEB 及源码归档。[v0.1.0 发布件](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/tag/v0.1.0)
