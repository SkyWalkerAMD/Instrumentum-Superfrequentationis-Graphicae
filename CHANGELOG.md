# 版本变更

## Unreleased (2026-12-25 JST)

本批次仅包含 `v0.4.0` 发布后的文档修订、审计记录、复验与验收方案及工程整改设计，未修改 `v0.4.0` 已发布的运行时代码或打包脚本。

- 文档同步与纠偏：移除 `README.md`、`CHANGELOG.md`、`docs/V04-PACKAGING.md` 与 `scripts/README.md` 中残留的候选版表述；将安装命令、升级基线（含手动降级回 `0.3.0` 前先停 `isg-compute.socket` 提示）、无头四包构建示例、五件发布 ELF 数量及无卡演示（`sim-v04.sh`、`isg-admin` 与 `umask 022` 要求）更新为 `0.4.0` 正式口径；修正 `docs/V04-AMD.md` 中关于实体 `amd.tuning.read` 与实际只读实现相冲突的描述；清理 `packaging/rpm/README.md` 的临时构建输出路径示例，并补齐各文档交叉链接。
- 新增 `v0.4.0` 交接与净室审计记录：核对 `v0.4.0`（`d1ff6b9`）源码归档（378 文件、16 个 workspace crate、唯一非 UTF-8 文件 `stress.spv` 为无调试信息的 SPIR-V 1.3 编译产物）及第三方许可声明，并明确区分三类验证范围（托管 CI 已通过的正式提交 `d1ff6b9`、修复前候选提交 `42792ff` 的本地四机矩阵，以及尚未执行的实体 GPU 验收）。[0.4 交接与净室审计](docs/audits/10-v04-handoff-and-cleanroom-audit.md)
- 新增四机最终产物复验手册：面向一次性虚拟机上的 Rocky Linux 8／9／10（SELinux Enforcing + `auditd`）与 Ubuntu 24.04，固化 `v0.4.0`（`d1ff6b9`）正式发布件 SHA-256 校验、离线依赖清单、审计窗口判定标准与回执归档步骤（四机最终产物实机复验尚未执行）。[0.4 四机最终产物复验](docs/V04-FOUR-MACHINE-REVERIFICATION.md)
- 新增实体 NVIDIA 与 AMD GPU 验收方案（先基线采证、后代码整改）：在未修改 `v0.4.0` 代码的基线上，按只读遥测、受控计算基线采证、以及持卡者授权与回退保护下的可逆写入顺序组织验收，并定义脱敏的标准化回执格式 `physical-gpu-receipt.v1`（实体 GPU 现场测试尚未执行）。[0.4 实体 GPU 验收方案](docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)
- 新增发布后问题整改设计（仅设计，尚未实施代码改动）：系统梳理待实机基线采证后择期推进的修复与变异测试方案，涵盖 SELinux `RefUnit` 与 `isg_compute_t` Vulkan ICD 策略边界、实体 NVIDIA `RealGpu` 缺失量化步长（`step=None`）引发的 `trials.rs` 回滚拒收问题、NVIDIA 专有 Vulkan ICD 沙箱与工作进程资源配额、GPU 失联后压测状态查询及 Vulkan 计时／尾批／退出宽限边界、以及 AMD 实机 `accept` 自动化、安全校验对齐与 CI 覆盖补齐。[0.4 发布后整改设计](docs/V04-POST-RELEASE-REMEDIATION-DESIGN.md)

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
