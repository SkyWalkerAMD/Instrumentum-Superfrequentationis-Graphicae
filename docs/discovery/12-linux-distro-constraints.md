# 12 · Linux 发行版、设备权限与运行环境

截至 2026-12-07。Ubuntu、Rocky Linux 和 RHEL 都有纯用户态的 GPU 管理、设备发现和进程间通信接口。最影响覆盖面的是**某款板卡是否由已加载的驱动提供目标操作、服务身份是否有权执行、设备重置后控制权能否安全交回**。下列判断来自发行版、内核或厂商文档。本文未在这些发行版或显卡上运行测试。

## Windows 证据如何约束映射

| 证据级别 | 对 Linux 问题的影响 |
|---|---|
| 已证实（Verified by REA） | 低层 PCI 枚举依赖 RTCore，标准 NVIDIA 控制另有厂商 API 路径；同名 I²C 或 VRM 功能可能选择不同后端。Profile 按硬件身份定位，运行序号用于选择。随包电源插件经 HID 采集，监控和控制使用各自的映射。Linux 需要分别验证这些边界。[底层依赖](08-ring0-dependency-surface.md) · [Profile](09-profiles-and-failsafe.md) · [插件](10-plugins-and-external-hw.md) · [MAHM](07-telemetry-and-mahm.md) |
| 部分推断（Inferred from config/strings/imports） | 发行配置和帮助给出启用条件，实机是否有传感器、用户是否允许写入、某个外部提供者是否在线，仍须核实。包中未识别出 WireView 专用插件。[插件覆盖](10-plugins-and-external-hw.md) |
| 受保护无法静态分析（Blocked by packer/obfuscation） | 08–10 未确认保护阻断上述主路径。未解出的板级虚调用不会自动产生一个可移植的 Linux 传输接口。[底层依赖](08-ring0-dependency-surface.md) |

## 发行版与兼容基线

表内 glibc 是系统用户态基线，内核号为厂商记录的实例或系列。以下先按各目标都有明确驱动资料的 x86-64 独显比较。NVIDIA 的发行版表还单列 RHEL 和 Ubuntu 的 Arm64/SBSA，Rocky 8–10 在该表列 x86_64；其他架构以及 Jetson 有各自的软件栈。跨架构需独立二进制与板卡验收。[NVIDIA 发行版、架构与验证表](https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/620/introduction.html)

| 目标 | glibc 与 CPU | 支持窗口与最有区别的验证项 |
|---|---|---|
| Ubuntu 22.04 LTS | 2.35，amd64 | 标准支持至 2027 年。服务器 GA 内核与桌面 HWE 内核分别核对驱动模块，包含内核更新后的冷启动。[系统包](https://packages.ubuntu.com/jammy/libs/libc6) · [HWE 生命周期](https://ubuntu.com/kernel/lifecycle) · [发布日历](https://ubuntu.com/project/docs/release-team/list-of-releases/) |
| Ubuntu 24.04 LTS | 2.39，amd64 | 标准支持至 2029 年。GA 与 HWE 分别留档；同一发行版内的 HWE 更新也会改变运行内核。[系统包](https://packages.ubuntu.com/noble/libc6) · [HWE 生命周期](https://ubuntu.com/kernel/lifecycle) · [发布日历](https://ubuntu.com/project/docs/release-team/list-of-releases/) |
| Ubuntu 26.04 LTS | 2.43，amd64 | 标准支持至 2031 年。Ubuntu Desktop 的 GNOME 会话仅提供 Wayland；验收需覆盖桌面与纯无头。更新版 NVIDIA 安装指南列有该发行版。[系统包](https://packages.ubuntu.com/en/resolute/amd64/libc6) · [桌面变更](https://documentation.ubuntu.com/release-notes/26.04/summary-for-lts-users/) · [发布日历](https://ubuntu.com/project/docs/release-team/list-of-releases/) |
| Rocky 8、RHEL 8 | 2.28，x86_64；8.10 验证样例为 4.18 系内核 | 最低用户态兼容目标。Rocky 8 已进入维护阶段，安全维护到 2029 年 5 月。RHEL 的一般维护和可选延长订阅分别核对。[验证组合](https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/620/introduction.html) · [Rocky 生命周期](https://docs.rockylinux.org/releases/) · [RHEL 生命周期](https://access.redhat.com/support/policy/updates/errata) |
| Rocky 9、RHEL 9 | 2.34，x86-64-v2；5.14 系内核 | Rocky 9 一般支持到 2027 年 5 月、安全维护到 2032 年 5 月。RHEL 9 另按订阅和次版本核对；两者分别验证签名与 Enforcing 策略。[RHEL CPU 基线](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/9/html/considerations_in_adopting_rhel_9/ref_architectures_considerations-in-adopting-rhel-9) · [Rocky 生命周期](https://docs.rockylinux.org/releases/) · [验证组合](https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/620/introduction.html) |
| Rocky 10、RHEL 10 | 2.39，x86-64-v3；6.12 系内核 | Rocky 10 一般支持到 2030 年 5 月、安全维护到 2035 年 5 月。RHEL 10 已移除原生 X.Org Server。按 v3 编译的程序还需单独核对旧主机 CPU。[RHEL 架构](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/pdf/considerations_in_adopting_rhel_10/index) · [RHEL 图形栈变更](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/html/10.0_release_notes/removed-features) · [Rocky 生命周期](https://docs.rockylinux.org/releases/) · [验证组合](https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/620/introduction.html) |

区间内六个 Ubuntu 短周期版本截至核对日均已结束维护。22.10、23.04、23.10 的截止月份依次为 2023-07、2024-01、2024-07；24.10、25.04、25.10 依次为 2025-07、2026-01、2026-07。它们可作为历史兼容样本，安全维护承诺需要另列。Rocky 要求跟进该大版本当前小版本；RHEL 的特定小版本维护取决于订阅和有效期限，共用 EL 主版本号无法替代这项检查。[Ubuntu 发布日历](https://ubuntu.com/project/docs/release-team/list-of-releases/) · [Rocky 版本政策](https://docs.rockylinux.org/releases/) · [RHEL 生命周期](https://access.redhat.com/support/policy/updates/errata)

**跨代 ELF。** 若拟用同一套 x86-64 CLI 与服务覆盖 EL8 到 Ubuntu 26.04，候选基线是 EL8 的 glibc 2.28 和最低目标 CPU 指令集。验收应检查最终 ELF 及其全部动态依赖要求的 GLIBC 符号版本；C++ 依赖另查 GLIBCXX 和 CXXABI，Rust 的 GNU 目标也要核对最终链接的 libc 与原生库。把桌面工具包、厂商可选符号留到对应组件加载，可减少服务启动的依赖。仍需在最老和最新系统分别运行；Red Hat 的不同 ABI 兼容等级有各自期限，直接硬件行为另需验证。[Red Hat 应用兼容政策](https://access.redhat.com/kb/rhel8-abi-compatibility) · [GCC 的 C++ ABI](https://gcc.gnu.org/onlinedocs/libstdc++/manual/abi.html) · [动态装载器](https://man7.org/linux/man-pages/man8/ld.so.8.html)

## 驱动、桌面与无头

以下为 NVIDIA 已发布的**具体补丁版本**，数据中心 OS 表和 GeForce 产品表承担不同证明责任。选定板卡时还需核对 PCI 产品、驱动补丁、内核模块类型、用户库版本和操作权限；同一编号分支内也可能扩大支持范围。

| 驱动取样 | 文档可以支持的结论 |
|---|---|
| 535.183.01、550.90.07 | 前者的数据中心 x86_64 表列 Ubuntu 22.04、EL8/9 的具体次版本；后者还列 Ubuntu 24.04。两份表各自的次版本上限均应保留。[R535 发行说明](https://docs.nvidia.com/datacenter/tesla/tesla-release-notes-535-183-01/index.html) · [R550 发行说明](https://docs.nvidia.com/datacenter/tesla/tesla-release-notes-550-90-07/index.html) |
| 570.86.15、570.124.04 | 前者的数据中心表含 Ubuntu 22.04/24.04、EL8/9；后者的 Linux 桌面产品清单明确包含 GeForce RTX 5090。Blackwell 要求 NVIDIA 开放内核模块，现场还需匹配固件、用户态库与设备功能。[R570 数据中心组合](https://docs.nvidia.com/datacenter/tesla/tesla-release-notes-570-86-15/index.html) · [桌面产品范围](https://download.nvidia.com/XFree86/Linux-x86_64/570.124.04/README/supportedchips.html) · [内核模块世代要求](https://developer.nvidia.com/blog/nvidia-transitions-fully-towards-open-source-gpu-kernel-modules) |
| 590.48.01 及后续 | 590.48.01 数据中心 x86_64 表包含 RHEL/Rocky 10.0–10.1 和 Ubuntu 22.04/24.04。后续 R620 安装指南的发行版目录表列 Ubuntu 26.04，不能据此补写 590.48.01 对 26.04 的验证记录。单项 NVML 能力另见第 11 项。[R590 发行说明](https://docs.nvidia.com/datacenter/tesla/tesla-release-notes-590-48-01/index.html) · [R620 安装指南](https://docs.nvidia.com/datacenter/tesla/driver-installation-guide/620/introduction.html) · [NVML 功能矩阵](11-linux-nvml-feasibility-matrix.md) |

**显示会话。** 传统依赖 NV-CONTROL 的操作要求 NVIDIA 管理的 X Server 和会话授权，Coolbits 的作用随功能、版本及板卡变化。570.86.16 版 nvidia-settings 已将时钟和风扇控制迁至 NVML，支持相应能力的设备在 Wayland 下也可操作，部分写请求现需更高权限。Xwayland 可运行 X11 客户端，不会为旧路径补齐 NVIDIA 管理扩展。纯无头应独立验证 NVML 初始化、读取、权限不足和有权写入后的回读；GPU 在最后一个客户端退出后可能去初始化，驱动持久化服务与用户调参 Profile 各自管理不同状态。[NVIDIA 570.86.16 桌面发行说明](https://www.nvidia.com/en-us/drivers/details/240524/) · [RHEL 10 图形栈](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/html/10.0_release_notes/removed-features) · [NVIDIA 无头设备生命周期](https://docs.nvidia.com/deploy/driver-persistence/latest/background.html)

## 内核信任、桌面会话与服务授权

- **Secure Boot 与 Lockdown。** 在启用 Secure Boot 的目标机上，须验证模块签名及其签发密钥已受运行内核信任，并核对模块与当前内核相配；Ubuntu 有发行版预编译驱动和 DKMS 签名／MOK 注册路径。Lockdown 另限制直接 PCI BAR 等底层通路。普通用户态服务通过已获准的驱动和设备接口申请操作。验收分别记录模块能否加载、NVML 能否初始化、所请求属性是否支持写入，内核更新后重新验证。[Ubuntu 驱动安装](https://ubuntu.com/server/docs/how-to/graphics/install-nvidia-drivers/) · [Ubuntu Secure Boot](https://documentation.ubuntu.com/security/security-features/platform-protections/secure-boot/) · [RHEL 模块签名](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/9/html/managing_monitoring_and_updating_the_kernel/signing-a-kernel-and-modules-for-secure-boot_assembly_managing-kernel-command-line-parameters-with-uki) · [Linux Lockdown](https://man7.org/linux/man-pages/man7/kernel_lockdown.7.html)
- **SELinux Enforcing。** 在 RHEL 和 Rocky 上分别验证服务域对设备节点、运行目录、遥测对象及控制 socket 的标签和许可。先核对传统属主、组和权限，再核对 SELinux；传统权限已拒绝时可能没有 AVC 拒绝记录。容器或服务还可能受设备白名单限制。把只读观察者与有权申请写入的客户端分开验证，错误报告要能区分设备缺失、后端拒绝和授权失败。[Red Hat SELinux](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/9/html-single/using_selinux/index) · [systemd 设备访问策略](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html)
- **热插拔与无登录运行。** udev 可按设备属性发现接口、管理节点权限并发布变更。系统服务须拥有持续有效且限定于目标设备的访问权，桌面用户获得的临时授权不足以证明无登录时服务仍可访问。Ubuntu 上若服务受 AppArmor 配置约束，也要核对设备和 IPC 访问规则。重插后重新识别设备、接口和固件能力，核对普通用户能读相应遥测却不能提交受限写操作。[udev](https://www.freedesktop.org/software/systemd/man/latest/udev.html) · [Linux hidraw](https://docs.kernel.org/hid/hidraw.html) · [Ubuntu AppArmor](https://documentation.ubuntu.com/security/security-features/privilege-restriction/apparmor/)

## 板级传感器与 USB 外设

| Windows 需求 | Linux 候选接口与缺口 | 实机验收 |
|---|---|---|
| 低层 PCI 枚举与多卡 Profile | 用 NVIDIA UUID 绑定物理 GPU，用 PCI 域／总线／设备／功能号复核当前拓扑，保留枚举序号作本次展示。掉卡、换槽、更换板卡和虚拟化设备视图都可能改变对应关系。 | 交换同型号卡的枚举顺序；缺失、重复或不匹配身份时标记为待确认，只有明确匹配的设备才接受原 Profile。[NVIDIA 设备标识](https://docs.nvidia.com/deploy/nvidia-smi/index.html) · [Windows 绑定](09-profiles-and-failsafe.md) |
| 非公版 VRM、电压、温度与风扇 | 优先使用已绑定驱动公开的 hwmon 特性，按标签、单位、读写属性和物理设备确认来源。I²C adapter 暴露且允许访问时才进一步评估 i2c-dev／SMBus；adapter 号可随重启变化，mux 还会出现逻辑子总线。某传感器的支持不推出调压或组合事务的支持。 | 在具名板卡上，记录芯片归属、绑定驱动、可用通道与总线支持的事务类型。未公开的 VRM 写项标记不可用，已由内核驱动拥有的设备维持单一控制者。[hwmon ABI](https://docs.kernel.org/hwmon/sysfs-interface.html) · [I²C 设备接口](https://docs.kernel.org/i2c/dev-interface.html) · [I²C 拓扑](https://docs.kernel.org/i2c/i2c-sysfs.html) |
| MSI 数字电源与 Safeguard+ | hidraw 可承载 HID 报告。识别兼容电源与接口、理解它上报的布局，才能取得每个连接器的告警或六路电流。只读遥测也可能需要发送合法查询。电源连接器与 GPU 身份的关联须由部署确认。 | 无登录服务可读正确接口。拔插后旧快照标为过期，额外状态读取失败与健康零值分开，告警动作仅作用于明确映射且支持限额的 GPU。[Linux hidraw](https://docs.kernel.org/hid/hidraw.html) · [Safeguard+ Windows 证据](06-safeguard-plus.md) |
| WireView 类功率计 | 厂商确认 Pro II 能以 USB 发送实时数据；独立社区项目报告了 CDC-ACM 串口直连和另行安装的 hwmon／后台服务两条路。属于特定设备的条件性输入，现有样本未建立它与 MSI HID 协议的绑定。 | 记录型号、固件、串口归属及连接器测点。直接串口与已有采集服务分别测试，避免两个读者同时消费同一设备流。若引入社区内核模块，还需独立验签和内核更新回归。[厂商说明](https://www.thermal-grizzly.com/en/blog/new-software-and-first-firmware-update-for-wireview-pro-ii) · [社区串口路径](https://github.com/emaspa/wireview-linux) · [社区 hwmon 提供者](https://github.com/emaspa/wireview-hwmon) |

## 休眠、故障与 IPC

**休眠与恢复。** logind 的 PrepareForSleep 区分准备进入休眠和唤醒，需完成睡前工作时可申请有时限的延迟抑制。NVIDIA 驱动按版本及发行配置使用内核回调或与 systemd 配合的电源管理。候选行为是暂停采样和新写入、记录当前所有者，条件允许时交回固件自动风扇；唤醒后等待 GPU 与 USB 提供者各自就绪，重新枚举、核对身份和能力，再按获准策略恢复。正常终止的交接没有给强杀、驱动失联或断电提供恢复保证。验收须同时观察控制请求、设备回读和风扇实际表现，并区分“USB 尚未上线”与“供电健康”。[systemd 登录与睡眠信号](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html) · [NVIDIA 电源管理](https://download.nvidia.com/XFree86/Linux-x86_64/570.86.16/README/powermanagement.html) · [风扇交接](05-fan-control-fsm.md)

**遥测发布。** POSIX 共享内存可作为同机只读快照候选，需定义对象权限、版本、长度、写者身份、发布代次和每项采样时间。共享页本身不提供整帧原子性。可用同步或完整帧发布语义让读者识别写入中、发布者重启和源集变动；新一帧也可能含交错轮询留下的旧读数。验收覆盖读者与写者并发、生产者消失、重连和零值／缺值／陈旧三种状态。已有 MAHM 客户端若要求 Windows 命名映射和二进制布局，需要单列兼容目标。[Linux POSIX 共享内存](https://www.man7.org/linux/man-pages/man7/shm_overview.7.html) · [MAHM 读写边界](07-telemetry-and-mahm.md)

**控制请求。** 本地具名 Unix 域 socket 能结合受控目录和 socket 模式、客户端对端凭据及 SELinux 策略判定权限。遥测可读和调参可写分开授权，每次控制请求绑定具体 GPU、动作和当前能力，报告驱动回读。若选 Linux 抽象 socket，其名称没有文件权限语义，必须另做对端与策略授权。验收覆盖两个本地用户、冒名客户端、并发控制者和服务重启后的旧连接。[Linux Unix 域套接字与对端凭据](https://www.man7.org/linux/man-pages/man7/unix.7.html) · [RHEL SELinux](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/9/html-single/using_selinux/index)

**支持声明的最小单位。** 建议记录“发行版及次版本、CPU 架构／指令集、运行内核、驱动补丁及模块类型、GPU／外设／固件、会话与权限、目标功能”。每组分别记录发现、读、获准写、回读、交接和故障恢复的结果。未实测的组合保留为文档可行或条件支持，板级专有功能、强杀后的硬件恢复和跨整代发行版的单一二进制仍为验收项目。
