# ISG 0.4.0 交接基线、净室与许可审计

**0.4.0 正式发布提交、公开源码归档与第三方许可声明通过源码级净室复核，托管 CI 三轮全部通过并发布 10 件正式资产；同时严格区分三类验证边界：修复前本地四机 104/104 回归仅覆盖 RC 提交 `42792ff`，终稿 `v0.4.0`（`d1ff6b9`）四机复验及 NVIDIA/AMD 物理 GPU 实卡验收均尚未执行。** 本审计日期为 `2026-12-25`（JST，Asia/Tokyo），以不可变标签 `v0.4.0` 及其公开归档为核验基线。[上版净室审计](09-v03-cleanroom-audit.md) · [四机终稿复验手册](../V04-FOUR-MACHINE-REVERIFICATION.md) · [物理 GPU 实卡验收计划](../V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) · [发布后整改设计](../V04-POST-RELEASE-REMEDIATION-DESIGN.md)

## 审计范围与核验基线

本轮复核面向 `v0.4.0` 正式发布基线（发布时间 `2026-12-23T08:56:47Z`），逐项核对 Git 提交、附注标签、源码归档、`Cargo.lock` 依赖、着色器二进制、许可公告及已留存的 CI 与 RC 验收证据。已发布标签 `v0.4.0` 及其源码归档保持只读不变，所有后续文档修正、复验与整改设计均在独立分支推进。

| 基线项目 | 核验值 |
| --- | --- |
| 正式发布提交（`main` / `v0.4.0^{commit}`） | `d1ff6b9b783dd977ac7f215d55495eef3990ee88` |
| 附注标签对象（`refs/tags/v0.4.0`） | `55a747e6a961d1bfd4441472f9a0f5f34afeae02` |
| 上一正式版基线（`v0.3.0^{commit}` / 标签对象） | `186fae38009b37f09c13878bc8bbdcd6b84f2c3c` / `9c976a127f52ff989885896366872634190986ea` |
| 修复前本地 RC 四机提交 | `42792ffeaa643d8d3f117622916288e8c30ad8d1` |
| 公开源码归档（`isg-0.4.0-src.tar.gz`） | 1,207,274 字节，SHA-256 `9363859c30909e95fe008d23adba0683d684754d7462b278a26febab03fbe5cb` |
| 归档文件数与树一致性 | 378 个普通文件（无外层前缀目录，无 `.git`），与提交 `d1ff6b9` 逐文件逐字节一致 |
| 工作区与锁定依赖 | 16 个工作区 crate（统一 `0.4.0` / `MIT`），373 个 crates.io 外部 crate（`Cargo.lock` 共 389 项） |
| 228 项 Rust 输入摘要（`rust_inputs.py`） | `5b9fdde68ad134ddd29568f611adc517ea30d1920dbbe9d79be4c2a1f7244986` |
| 发布构建配方摘要（`--release-recipe`） | `3a1878293b165f25759984bedea1e4b58b5a7d13b17dbe30309d4485daf9ae67` |
| 工具链与目标 ABI | MSRV `1.89`，CI 固定 Rust `1.100.1`，`x86_64-unknown-linux-gnu` / `x86-64-v2` / `glibc 2.28` |

`isg-0.4.0-src.tar.gz` 采用平铺根结构（解包时须显式指定 `-C <目标目录>`），解压后净荷 6,269,738 字节。`.cargo/config.toml` 固定 `SOURCE_DATE_EPOCH=1796601600` 并关闭发布增量编译。已核对的 `v0.4.0` 全部 10 件正式发布资产摘要如下（清单文件 `SHA256SUMS` 自身 SHA-256 为 `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9`）：[构建输入算法](../../scripts/rust_inputs.py) · [发布配方](../../scripts/build-release.sh) · [ELF 检查](../../scripts/inspect-elf.py)

| 正式发布资产 | 核验 SHA-256 | 说明 |
| --- | --- | --- |
| `isg-0.4.0-src.tar.gz` | `9363859c30909e95fe008d23adba0683d684754d7462b278a26febab03fbe5cb` | 378 文件净室源码归档 |
| `isg-0.4.0-1.el8.x86_64.rpm` | `a623dd40a637d75a1f28b98c5e895a284c1118d08041ad012226ce72aaa8952d` | EL 核心包（含 4 无头 ELF 与 SELinux 模块） |
| `isg-gui-0.4.0-1.el8.x86_64.rpm` | `bc450cedea5e3f4372a773ae672ae9f17a63d6840d51261d68e5acefa994eeb4` | EL 桌面包 |
| `isg_0.4.0-1_ubuntu22.04_amd64.deb` | `20ebead747bbc5f27dddcfcc6e2add798f77a255814c65ee89291bf3e762b3a3` | Jammy 核心包（`/lib` 单元与 udev 路径） |
| `isg_0.4.0-1_ubuntu24.04_amd64.deb` | `b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e` | Noble 核心包（`/usr/lib` 路径） |
| `isg_0.4.0-1_ubuntu26.04_amd64.deb` | `b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e` | Resolute 核心包（与 24.04 逐字节一致） |
| `isg-gui_0.4.0-1_ubuntu22.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | Jammy 桌面包 |
| `isg-gui_0.4.0-1_ubuntu24.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | Noble 桌面包（三版桌面 DEB 逐字节一致） |
| `isg-gui_0.4.0-1_ubuntu26.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | Resolute 桌面包 |
| `SHA256SUMS` | `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9` | 上述 9 件资产的发布校验清单 |

## 公开文件、二进制着色器与净室核查

本轮源码复核覆盖全部 378 个普通文件（较 `v0.3.0` 的 310 个增加 68 个），其中 7 个为隐藏配置与工作流文件（`.cargo/config.toml`、`.gitattributes`、`.gitignore` 及 `.github/workflows/` 下 4 项）。归档内目录项、符号链接、硬链接及越界路径均为 **0 项**；文件权限为 351 项 `0o644` 与 27 项 `0o755`（全部 23 个 `.sh` 脚本均为 `0o755` 纯 LF）。其余 377 个文本文件均为有效 UTF-8，BOM、CRLF、孤立 CR 及缺少末尾换行均为 **0 项**。

全部 378 个文件中仅存在 **1 个非 UTF-8 二进制文件**：`crates/isg-compute-worker/shaders/stress.spv`（1,776 字节，SHA-256 `a143ea2e63ad581ea573231e4631ea00693719d2f2366bdf0b5e234f604d4069`），对应 19 行原创 GLSL 计算着色器源码 `crates/isg-compute-worker/shaders/stress.comp`（636 字节，SHA-256 `5bd743cb630d54d5e06cb3564c567928e28fb92f002d7d4da3a11817274f1bd0`），摘要与 [计算工作进程规格](../V04-COMPUTE-WORKER.md) 一致，由 `vulkan.rs` 嵌入并计入 `scripts/rust_inputs.py` 输入摘要。完整指令流解析确认该文件为合法 SPIR-V 1.3（魔数 `0x07230203`，444 字 / 117 条指令，生成器标识 `0x0008000b`），经 `-g0` 剥离调试段，不含任何 `OpSource`、`OpName`、`OpMemberName`、`OpString`、`OpLine` 或 `OpModuleProcessed` 调试路径或符号泄漏；二进制内仅出现 `GLSL.std.450` 与入口名 `main` 两处字符串及与 `stress.comp` 一致的常量（`0`、`1`、`0x85ebca6b`、`64`）。全树不存在其他 ELF、PE、Mach-O、目标文件或静态库，全部 3 个 `.c` 文件均为净室 NVML ABI 测试夹具。[着色器源码](../../crates/isg-compute-worker/shaders/stress.comp) · [嵌入 SPIR-V](../../crates/isg-compute-worker/shaders/stress.spv) · [Vulkan 执行器](../../crates/isg-compute-worker/src/vulkan.rs) · [NVML 测试夹具](../../crates/isg-nvml-hal/tests/fixtures/public_nvml.c)

对全部 378 个文件执行净室、范围与隐私核查：

- **逆向产物与私有信息**：反编译特征、自动生成私有符号（`sub_*`/`FUN_*`/`DAT_*`/`loc_*`）、原始厂商 LUT 转储、受限协议标识及厂商图稿拷贝均为 **0 项**。
- **范围约束**：纯 CPU 或系统内存超频实现代码在 `crates/` 中为 **0 项**；既有 36 份 `docs/discovery/` 发现文档与黄金向量以及 `docs/audits/01-*..09-*` 全部 9 份历史审计较 `v0.3.0` 逐字节保持不变；源码中的完整 GPU UUID 字面量均可回溯至公开模拟器拓扑（`GPU-00000000-0000-4000-8000-00000000000a` / `...000b`）或 `crates/isg-compute-worker/src/device.rs` 中的合成 `[0xab; 16]` 单元测试夹具（`GPU-ABABABAB-...` / `MIG-ABABABAB-...`），不含任何真实硬件 UUID。[模拟器拓扑](../discovery/deep/14-virtual-hardware-simulator-spec.md) · [计算设备匹配](../../crates/isg-compute-worker/src/device.rs)
- **隐私与凭据**：凭据、私钥、令牌、本地工作站路径、私有域名及内部测试环境主机标识均为 **0 项**。
- **非阻断卫生与文档漂移记录**：已发布标签内 `packaging/rpm/README.md` 第 6 行留有含临时构建工作目录前缀的相对输出路径（非凭据、非宿主机绝对路径，后续分支已规范为 `../out/isg-rpm`）；`README.md`、`CHANGELOG.md`、`docs/V04-AMD.md`、`docs/USER-GUIDE.md` 与 `docs/V04-PACKAGING.md` 亦存在残留的候选版措辞、旧 `0.3.0` 包名、遗漏 `-p isg-compute-worker` 的构建示例及 AMD 物理只读调优表述矛盾。上述问题统一在基于 `v0.4.0` 切出的后续分支修正，不改写已发布标签。此外，托管 CI 当前尚未对 `stress.comp -> stress.spv` 执行自动重编译比对，也未单独执行 MSRV `1.89` 编译检查。[RPM 构建说明](../../packaging/rpm/README.md) · [项目自述](../../README.md) · [变更日志](../../CHANGELOG.md)

## Rust 依赖与第三方许可复核

工作区较 `v0.3.0` 的 14 个成员新增 `isg-amdgpu` 与 `isg-compute-worker` 两个 crate，全部 16 个成员均继承项目 `MIT` 许可、`0.4.0` 版本、2021 edition 与 MSRV `1.89`。`Cargo.lock`（v4，SHA-256 `528a08158bde4c23a58b2c2adab14e5e3f97b9be0290859fa239c942980bc201`）共锁定 389 个包，含 16 个工作区成员与 373 个 crates.io 外部 crate，全部具备校验和，无 Git 或非 crates.io 外部依赖。较 `v0.3.0` 的 372 个外部 crate，仅新增 1 个外部包 `ash 0.38.0+1.3.281`（`MIT OR Apache-2.0`，校验和 `0bb44936d800fea8f016d7f2311c6a4f97aebd5dc86f09906139ec848cf3a46f`），其余 372 个包的名称、版本与校验和均无变化。[项目许可证](../../LICENSE) · [工作区清单](../../Cargo.toml) · [AMD 后端清单](../../crates/isg-amdgpu/Cargo.toml) · [计算工作进程清单](../../crates/isg-compute-worker/Cargo.toml)

| Linux x86-64 默认构建 | 普通与构建依赖外部 crate | 公告内去重许可正文 | 较 v0.3.0 的变化 |
| --- | ---: | ---: | --- |
| 四个无头程序（`isgd` / `isgctl` / `isg-sim` / `isg-compute-worker`） | 113 | 68 | 增加 1 个外部 crate（`ash-0.38.0+1.3.281`）与 2 段许可正文 |
| 桌面程序（`isg-gui`） | 210 | 238 | 无增减（`GUI-NOTICES.txt` 逐字节不变） |

两组公告共覆盖 233 个不同外部 crate，全部与 `Cargo.lock` 匹配，公告头部全部引用编号均在正文区唯一定义且被使用。核心无头组零 copyleft 依赖；对双重许可 `ash` 选用 `MIT` 与核心 RPM 标签 `MIT AND ISC AND Unicode-3.0 AND Unicode-DFS-2016` 一致。`licenses/RUST-LIBRARY-NOTICES.txt`（1,426,839 字节，SHA-256 `b16ee8324c730b14f1d5e1fb4ae9aea8169457312fc5c6d7169ab6aa05490d55`）较 `v0.3.0` 逐字节不变，对应 Rust `1.100.1` 标准库上游 `COPYRIGHT-library.html`（SHA-256 `626556344c12679d7cab2c1aa2ce80de01937b62c2c88c62f0650a469be18799`，保留 1,675 个非空文本段与 265 个预格式化区块）。桌面 SVG 图标（SHA-256 `0d356b9ba199ef9d9200b88860077f4ec3af37a29a11663520236b3db2b622fe`）、嵌入式字体许可（`OFL-1.1`、`Ubuntu-font-1.0`、`Bitstream-Vera`）及 `licenses/wayland-blur.xml`（`LGPL-2.1-or-later`）均与 `v0.3.0` 逐字节一致，RPM 配方与 DEB `copyright` 拼装规则与公告文件吻合。[核心依赖公告](../../licenses/CORE-NOTICES.txt) · [桌面依赖公告](../../licenses/GUI-NOTICES.txt) · [Rust 标准库公告](../../licenses/RUST-LIBRARY-NOTICES.txt) · [桌面图标](../../packaging/desktop/isg-gui.svg) · [RPM 配方](../../packaging/rpm/isg.spec) · [DEB 配方](../../packaging/deb/build.sh)

## 42792ff..d1ff6b9 最终安全修复摘要

RC 提交 `42792ff` 在首轮托管 CI（运行 `50988415335`）中的 `Ubuntu 22.04 VM / DEB / systemd` 作业失败：仅使用 `TemporaryFileSystem=/run:ro` 并不足以在所有环境中隔绝宿主机 Unix 域套接字的可见性，而对宿主机套接字的只读视图仍允许发起 `connect()`。正式发布提交 `d1ff6b9`（*Mask host IPC directories in the compute unit and verify all private sockets*）对 `42792ff` 仅改动 **2 个文件**，未触及任何 Rust 源码或依赖（因此工作区 Rust 输入摘要与 Cargo 单元测试集合保持不变）：

1. [计算服务单元](../../packaging/systemd/isg-compute@.service)（第 44–46 行）：在 `TemporaryFileSystem=/run:ro` 与 `BindReadOnlyPaths=-/run/udev/data` 之下新增 `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus`，独立屏蔽全部四个宿主机 IPC 套接字目录，强制工作进程仅使用经由 fd 3 传入的套接字激活连接。
2. [已安装计算工作进程校验](../../scripts/test-installed-compute.py)（第 94–100 行）：将 `run/isg-sim/device.sock` 纳入私有命名空间禁见探测集合（与 `dev/nvidiactl`、`dev/kfd`、`dev/mem`、`dev/port`、`run/isg/isgd.sock`、`run/isg-compute/worker.sock`、`run/dbus/system_bus_socket` 共 8 项），并将 `os.path.lexists(...)` 替换为严格 `(root / hidden).lstat()` 检查，仅在返回 `FileNotFoundError`（`ENOENT`）时放行，避免权限拒绝等其他错误被误判为路径不存在。

## 三类验证边界严格区分

下表对 `v0.4.0` 当前的三类验证证据与未覆盖边界作硬性区分，禁止将其中任何一类的结论外推替代另一类：

| 验证维度 | 对应提交 | 当前状态 | 可证明范围 | 不可证明范围 |
| --- | --- | --- | --- | --- |
| 正式版托管 CI | `d1ff6b9` | 已通过（三轮零警告） | 5 ELF 跨构建/主干与标签逐字节一致；`x86-64-v2`/`glibc 2.28`/Nehalem；Ubuntu 22.04/24.04/26.04 VM DEB+systemd；EL 容器用户态 RPM；Xvfb 桌面与历史客户端；10 件发布资产校验 | EL 实机启动态 `systemd` 与 SELinux `Enforcing` / `auditd` 窗口；EL `0.3.0 -> 0.4.0 -> 0.3.0` 服务升降级；物理 NVIDIA/AMD GPU；2 项 `#[ignore]` 测试与 2 项 root `isg-sim` 权限用例 |
| 修复前本地 RC 四机矩阵 | `42792ff` | 已通过（104/104，属修复前 RC） | Rocky 8.10/9.9/10.3 Enforcing + Ubuntu 24.04 在 `42792ff` 上的 `0.3.0 -> 0.4.0 -> 0.3.0` 全链路与审计窗口零拒绝 | 不能代表终稿 `d1ff6b9` 发布包；未在 Rocky 8/9/10 Enforcing（systemd 239/252/257）下执行 `InaccessiblePaths` 与严格 `ENOENT` 探针；未触及物理 GPU |
| 物理 NVIDIA / AMD GPU 实卡验收 | `d1ff6b9` | **未运行（pending）** | 尚无实卡证据 | 模拟器、mock NVML 与 Mesa 软件 Vulkan 均不可替代真实 NVML 量化回读、`amdgpu` sysfs/OverDrive、DRM 显示接口、专有/RADV Vulkan ICD 沙箱行为与真实进程内存/线程占用 |

### 1. 正式版托管 CI（`d1ff6b9`）

在 `d1ff6b9` 修复落地后，托管 GitHub Actions 在开发分支、主干与附注标签上连续完成三轮完整验证，全部作业通过且注解与警告数均为 **0**：[CI 工作流](../../.github/workflows/linux.yml) · [发布工作流](../../.github/workflows/release.yml)

| 触发引用 | Actions 运行编号 | 通过检查数 | 注解 / 警告 | 核心验证内容 |
| --- | --- | ---: | ---: | --- |
| `codex/isg-v0.4.0`（修复前对比） | `50988415335` | 13/15（失败 1、跳过 1） | 1 / 0 | 暴露 `42792ff` 在 Ubuntu 22.04 VM 计算工作进程对宿主套接字的隔离缺口 |
| `codex/isg-v0.4.0`（终稿） | `51281415719` | 15/15 | 0 / 0 | 全部工作区/Clippy、独立 Rocky 8 五 ELF 与 Nehalem、EL 容器、Ubuntu 三版 VM、桌面与资产校验 |
| `main`（终稿） | `51285041715` | 15/15 | 0 / 0 | 同上，作为标签发布前主干可复现基准 |
| `v0.4.0`（附注标签） | `51288594215` | 17/17 | 0 / 0 | 含全部 15 项测试、主干与标签 5 件发布 ELF 逐字节比对及 10 件正式资产发布 |

托管 CI 证明了终稿 `d1ff6b9` 在 Ubuntu 22.04 / 24.04 / 26.04 虚拟机上通过完整 DEB、systemd 与更新后的 `test-installed-compute.py` 校验，并证明 5 件发布 ELF（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`）在独立 Rocky 8 构建之间及 `main` 与 `v0.4.0` 标签之间逐字节一致。但托管 CI 中 Rocky 8/9/10 与 RHEL UBI 8/9/10 仅运行容器用户态检查，无法启动 EL `systemd` 或验证 SELinux `Enforcing` 与 `auditd`；此外，托管 CI 未运行 `crates/isg-compute-worker/src/self_check.rs`（软件 Vulkan 位翻转）与 `crates/isgd/src/stress_physical04.rs`（已安装作用域）2 项 `#[ignore]` 测试，且未以 root 执行 `crates/isg-sim/tests/{socket.rs,storage_paths.rs}` 中的权限断言。

### 2. 修复前本地 RC 四机回归（`42792ff`）

在 `42792ff` 阶段，工作区质量基线（`rc-summary.json`）共执行 44 个测试二进制、列出 527 项用例，默认通过 523 项、失败 0 项、忽略 4 项（排除 1 项嵌套回放；其中 `root-config-ancestor`、`software-vulkan-bit-error` 与 `installed-scope-rust` 3 项单独通过，另 1 项为子进程入口 `synthetic_peripheral`），89 项黄金向量、53 项扫描与压力向量、Clippy 及 rustfmt 均通过。同提交的本地四机虚拟机全链路回归（`matrix-summary.json`）合计通过 **104/104**（每机 `v04`: 5 + `process`: 18 + `installed-unit`: 1 + `systemd`: 2 = 26 项）：[四机演练脚本](../../scripts/rehearse-v04.py) · [整机审计验收](../../scripts/test-package-audit.py)

| 目标虚拟机 | 包类型 | 用例通过 | 往返与冷装卸载 | `outer_avc` | `outer_user_avc` | `denied` | `lost` | 备注 |
| --- | --- | ---: | --- | ---: | ---: | ---: | --- | --- |
| Rocky 8.10（Enforcing） | RPM | 26/26 | `0.3.0 -> 0.4.0 -> 0.3.0` + 干净安装/卸载 | 0 | 6 | 0 | `[0, 0]` | 4 个运行窗口与显式 `StopUnit` 均为 `0 AVC / 0 USER_AVC`；生命周期 6 条 `dbus-daemon` `received policyload notice` 按时间戳与 `seqno 2..=7` 逐条对应 6 次 RPM/SELinux 事务 |
| Rocky 9.9（Enforcing） | RPM | 26/26 | `0.3.0 -> 0.4.0 -> 0.3.0` + 干净安装/卸载 | 0 | 0 | 0 | `[0, 0]` | `policy_notices=[]`，各窗口零拒绝 |
| Rocky 10.3（Enforcing） | RPM | 26/26 | `0.3.0 -> 0.4.0 -> 0.3.0` + 干净安装/卸载 | 0 | 0 | 0 | `[0, 0]` | `policy_notices=[]`，各窗口零拒绝 |
| Ubuntu 24.04 | DEB | 26/26 | `0.3.0 -> 0.4.0 -> 0.3.0` + 干净安装/卸载 | 0 | 0 | 0 | `[0, 0]` | `policy_notices=[]` |

上述 104/104 结果仅证明 `42792ff` 候选包的行为，不能证明终稿 `v0.4.0`（`d1ff6b9`）新增的 `InaccessiblePaths=` 挂载隔离在 Rocky 8（systemd 239）/ Rocky 9（252）/ Rocky 10（257）SELinux `Enforcing` 下同样零 AVC、零命名空间启动回归。终稿四机复验当前为 **未运行（待执行）**。

### 3. 待执行的物理 NVIDIA/AMD GPU 实卡验收与 136 项覆盖映射

截至本审计日期，物理 NVIDIA 与 AMD GPU 实卡验收状态均为 **未运行（`physical_gpu: "pending"`）**。源码覆盖对照表（`coverage-136.json`，基于 `42792ff` 生成并明确标注 `"source crosswalk; physical-device qualification is separate"`）仅反映公开源码契约与实现边界，不构成实卡合格证明。全表共映射 **136** 项（NVIDIA **102** 项、AMD **34** 项，两厂商规格序号各自独立）：[v0.4 GPU 计算规格](../V04-GPU-COMPUTE-SPEC.md) · [NVIDIA 支持说明](../V04-NVIDIA.md) · [AMD 支持说明](../V04-AMD.md) · [硬件验收记录](../HARDWARE-ACCEPTANCE.md)

| 处置类别（`disposition`） | NVIDIA | AMD | 合计 | 源码归口与边界说明 |
| --- | ---: | ---: | ---: | --- |
| `no_equivalent_contract` | 55 | 9 | 64 | 无公开等价 Linux 契约，按规格保持 `unsupported` / `unavailable` |
| `capability_gated_read` | 20 | 10 | 30 | 受能力门控的只读遥测（公开 NVML 或 `amdgpu` sysfs/hwmon） |
| `bounded_existing_control` | 11 | 0 | 11 | 既有受界 NVIDIA 标量/功耗/风扇控制（实卡量化回读待验证） |
| `lifecycle_identity` | 4 | 6 | 10 | 设备发现、PCI BDF/代际标识与拓扑绑定 |
| `display_subset` | 7 | 2 | 9 | 通过 DRM sysfs 读取的只读显示连接器子集 |
| `simulated_control` | 3 | 6 | 9 | 仅限模拟器环境的高级控制（物理 NVIDIA V/F 写与物理 AMD 写保持 `unsupported`） |
| `telemetry_subset` | 2 | 1 | 3 | 公开遥测子集（保留原始单位，缺失字段不伪造为 `0`） |
| **合计** | **102** | **34** | **136** | **仅源码对照；实卡验证均待执行** |

## 发布后跟踪事项与关联文档

基于本次静态基线复核与边界拆分，后续工作按“先文档与复验基准、先原版实卡基线采集、后代码与策略整改”的顺序由以下三份文档持续跟踪：

1. [四机终稿复验手册](../V04-FOUR-MACHINE-REVERIFICATION.md)：定义使用终稿 `v0.4.0`（`d1ff6b9`）与 `v0.3.0` 官方资产在 Rocky 8.10 / 9.9 / 10.3（SELinux `Enforcing`）及 Ubuntu 24.04 一次性虚拟机上复验的 SHA-256 门禁、`--plan` / `--preflight` / `--run` 流程、Rocky 8 `policyload` 逐条对齐准则及独立收据留存规范（不覆盖旧 RC 证据）。
2. [物理 GPU 实卡验收计划](../V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)：定义针对原版 `v0.4.0`（`d1ff6b9`）在 NVIDIA 与 AMD 物理 GPU 上的分阶段基线验收流程（只读遥测/DRM/调优读取 -> 授权 `vulkan_hardware` 计算基线与进程 RSS/线程/SELinux 观测 -> 严格限定的 NVIDIA 设备所有者授权可逆写入）与脱敏收据格式。
3. [发布后整改设计](../V04-POST-RELEASE-REMEDIATION-DESIGN.md)：汇总静态审计中已定位的待整改项工程设计（包括 SELinux `RefUnit` 权限与计算域 Vulkan ICD 沙箱、物理 NVIDIA `RealGpu` 未知步进下的量化回滚拒绝风险、专有 NVIDIA Vulkan ICD 与工作进程资源配额、计算压测运行时与协议校验边界、AMD 自动化实卡验收及打包/CI 盲区）；所有运行时代码与策略改动均待原版实卡基线收据完成后按门禁实施。

本审计文档记录 `v0.4.0`（`d1ff6b9`）的交接静态基线与验证边界；后续四机终稿复验与物理 GPU 实卡验收结果将作为独立增量收据归档，不追溯篡改已发布标签 `v0.4.0`。
