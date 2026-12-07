# ISG 0.2.0 发行包与 ABI 审计

四个 x86-64 发行程序的最高导入符号均为 `statx@GLIBC_2.28`。同一对 EL8 RPM 在 Rocky 8、9、10 的完整 Enforcing 系统上完成从 0.1 升级、桌面增删及核心装卸。Ubuntu 24.04 使用本机生成的 DEB 完成相同的包事务。完整 Nehalem 虚拟机、X11 和原生 Wayland 均有实际窗口记录。

## 原生发行 ELF

Rocky Linux 8.10 的原生 GNU 构建使用 Rust/Cargo 1.100.1、GCC 8.5.0、glibc 2.28。Rust 目标为 `x86_64-unknown-linux-gnu`，编译参数为 `-Ctarget-cpu=x86-64-v2 -Clinker=/usr/bin/gcc`，C/C++ 使用 `-march=x86-64 -mtune=generic`。独立复算 130 个 Rust 输入得到 `9d29429fff3183365e3ab3c03851deaeec8b1d39390c91960f3167ae14674bcb`，Cargo.lock 的 SHA-256 为 `27dbe83d829f111c2b48bc9b09b7cf25ca30767acfa6ead428c12a06fa75a1b4`。[原生离线构建](../../scripts/build-release.sh) · [输入清单算法](../../scripts/rust_inputs.py)

从四件 ELF 的程序头、动态表、GNU 版本需求与未定义动态符号读得以下结果。四件都是 ELF64 小端 x86-64，解释器均为 `/lib64/ld-linux-x86-64.so.2`。四件共同直接需要 `ld-linux-x86-64.so.2`、`libc.so.6`、`libdl.so.2`、`libgcc_s.so.1`、`libm.so.6`、`libpthread.so.0`。全部缺少 RPATH、RUNPATH 和 RELR。

| 程序 | SHA-256 | 最高导入符号 | 共同六库之外的 DT_NEEDED |
| --- | --- | --- | --- |
| `isgd` | `aba4cfd7b0ab1b7e669b49dae4b3bfbdd3d9a9b3b624209a2bdab5cfa81f0c38` | `statx@GLIBC_2.28` | `librt.so.1` |
| `isgctl` | `a6dee10fa002113cb32d5f1779115518f49f520c303396e4ac57ea9a60b36213` | `statx@GLIBC_2.28` | 无 |
| `isg-sim` | `e26794c522e73ce20ae0fb5cad4d003e51737d79efaf2367c2ed23ba96956ac9` | `statx@GLIBC_2.28` | 无 |
| `isg-gui` | `079a9cf03cc9783f11fca0f2c549cc60b355f0b84003a4a947d0e6ed355220dc` | `statx@GLIBC_2.28` | 无 |

四件 ELF 均未声明 GNU x86 ISA 等级属性。静态门禁拒绝损坏的校验表、超限的 GUI GLIBC 需求、混入无头程序的图形直接依赖、v3 属性、`target-cpu=native` 及不匹配的 Rust 源摘要。完整 Rocky 8 虚拟机逐一检查 8 个 Nehalem vCPU，均具备 CX16、SSE3/SSSE3、SSE4.1/4.2、POPCNT 等 v2 特性，未暴露 AVX、AVX2、BMI1/2 或 AVX-512。客体内核实际启动原生模拟器、守护进程、CLI 与 GUI，普通监控账户在 Xvfb 上以 Glow/llvmpipe 完成 24 帧、1200 × 800 的已连接只读窗口。该运行证据覆盖执行过的代码路径。[ELF 门禁](../../scripts/inspect-elf.py) · [六个反例](../../scripts/test-elf-rejections.py) · [v2 实窗用例](../../scripts/check-v2.sh) · [QEMU 型号与 ABI 对照](https://www.qemu.org/docs/master/system/qemu-cpu-models.html)

Nehalem 验收使用 Rocky 8.10 与 glibc 2.28。RHEL 10 的 x86_64 操作系统本身要求 x86-64-v3，运行该系统时仍须满足发行版的 CPU 要求。[RHEL 10 架构要求](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/pdf/considerations_in_adopting_rhel_10/index)

## 升级输入

升级基准取自已发布的 v0.1.0。先将发布清单与工作流固定的 SHA-256 `33c71ba7a0ffbbc41cb2a2b989334cde23b2632a99bc86fb21954c1ea294ad0e` 对照，再逐件重算四个旧包的 SHA-256。三份 DEB 的 control 均为 `isg 0.1.0-1 amd64`。下表中的安装路径直接取自对应 DEB 的 data 归档。[v0.1.0 发行页](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/tag/v0.1.0) · [CI 固定的升级基线](../../.github/workflows/linux.yml)

| 0.1.0 发行件 | SHA-256 | 核心服务及 udev 规则位置 |
| --- | --- | --- |
| EL8 RPM | `343ffb388a8e6f62fcf07dd071369591cf017285c92a3a453e25c93070119eb3` | `/usr/lib` |
| Ubuntu 22.04 DEB | `b2a9e2d14e1da1178ffc9579a74448a237349b5e2cfde829335caeeea3d0804d` | `/lib` |
| Ubuntu 24.04 DEB | `4b900df08c48532d15ed1d244d906d7c644b94c4fd0bbbd6fa632c2449447b45` | `/usr/lib` |
| Ubuntu 26.04 DEB | `5d9409dc2553a8cb760f22d50b4d4c9a668c4bee0fac1fa307394c9a96d25b12` | `/usr/lib` |

每次升级先用已安装的 0.1 CLI 保存绑定 PCI BDF 和 UUID 的 200 W 模拟配置，并选为启动配置。0.2 的验收在同一持久目录逐文件复核摘要，读回配置，查询启动保护，核对未确认配置的模拟写入数为零。随后在卸载、重新安装核心和再次卸载后核对保留数据。[升级用例](../../scripts/test-package-profile.py) · [包事务](../../scripts/test-package.sh)

## 桌面运行库

对锁定的 Linux 目标解析 Cargo 依赖，核心三个程序的普通和构建依赖均未引入图形工具包。GUI 启用 eframe 的 `default_fonts`、`glow`、`x11`、`wayland`。winit、glutin 及其输入后端按会话加载显示、键盘和 GL 接口。逐个核对 GUI 发行件，表中 11 个版本化 SONAME 均存在于程序中。包管理器在安装时为两种会话准备这些运行库。[工作区依赖](../../Cargo.toml) · [包依赖校验](../../scripts/check-package-split.py)

| 用途 | RPM 的 64 位 SONAME 能力 | Ubuntu DEB 的直接依赖 |
| --- | --- | --- |
| X11、XCB 和光标、输入 | `libX11.so.6`、`libX11-xcb.so.1`、`libxcb.so.1`、`libXcursor.so.1`、`libXi.so.6` | `libx11-6`、`libx11-xcb1`、`libxcb1`、`libxcursor1`、`libxi6` |
| 键盘映射 | `libxkbcommon.so.0`、`libxkbcommon-x11.so.0` | `libxkbcommon0`、`libxkbcommon-x11-0` |
| Wayland 显示和 EGL 窗口 | `libwayland-client.so.0`、`libwayland-egl.so.1` | `libwayland-client0`、`libwayland-egl1` |
| OpenGL、EGL | `libGL.so.1`、`libEGL.so.1` | `libgl1`、`libegl1` |

另开 8 帧、已认证的 Rocky 8 X11 会话，只对该 GUI 进程启用 glibc 的 `LD_DEBUG=files`。加载器将 `libX11.so.6`、`libX11-xcb.so.1`、`libXcursor.so.1`、`libXi.so.6`、`libxkbcommon-x11.so.0`、`libGL.so.1` 的首次动态加载归因于 `isg-gui`。同一进程中，`libX11.so.6` 引入 `libxcb.so.1`，XKB X11 库引入 `libxkbcommon.so.0`。在发行版 RPM 数据库中，表中 11 项均查到实际安装的 64 位提供者。

在 Rocky 10 用普通监控账户另开 Mutter 49.4 原生 Wayland 会话，禁用 X11 并清除 `DISPLAY`。读取得到 `WAYLAND_DISPLAY=wayland-0` 的 GUI 进程自身的可执行内存映射，实际映射了 `libwayland-client.so.0`、`libwayland-egl.so.1` 和 `libEGL.so.1`。逐文件读取 ELF SONAME 与 RPM 所属关系，提供包分别为 libwayland-client 1.25.0、libwayland-egl 1.25.0、libglvnd-egl 1.7.0。该窗口完成 48 帧、1272 × 768，并返回已认证的只读模拟设备会话。

两个桌面包另外要求 `hicolor-icon-theme`。Desktop Entry 使用 `Exec=isg-gui`、`Icon=isg-gui` 和 `Terminal=false`。AppStream 组件 `io.github.skywalkeramd.isg` 引用同一个桌面文件、图标和可执行文件。核心用户只需安装 `isg`。硬件后端运行时另行打开驱动提供的 `libnvidia-ml.so.1`，本次模拟测试的显示库检查与物理驱动验收各有独立范围。[桌面元数据校验](../../packaging/desktop/check.py) · [NVML 加载器](../../crates/isg-nvml-loader/src/lib.rs) · [硬件验收](../HARDWARE-ACCEPTANCE.md)

## 软件包与许可证

下列 SHA-256 标识本轮实际核对的修订包。

| 平台 | 核心 `isg` | 桌面 `isg-gui` |
| --- | --- | --- |
| Rocky 8 原生 RPM，`0.2.0-1.el8.x86_64` | `dd6887304e556ba936e6756f067a1b2a73408beb6c17453c8beb2c3398bd89d1` | `9ad24be42fefc69d432a15d20600d806e8b5e432effb4422a46fc77d34e68864` |
| Ubuntu 24.04 原生 DEB，`0.2.0-1 amd64` | `78fd202ed9699b615c33ad0771348a2f64400152a01bbac10dec0442ae5fd05c` | `ddab4769f26c0f46f4002300cc6302d358b90d0e0d24e3645eb124f3482248ca` |

从 RPM 包头读到 GUI 强依赖 `isg(x86-64) = 0.2.0-1.el8`，核心的强、弱依赖和初始 ELF 加载闭包中均无 X11、OpenGL、Wayland、GTK 或 Qt。核心单独拥有三个无头程序、systemd unit、udev 规则、模拟配置模板及 RPM 的 SELinux 策略。GUI 拥有桌面程序、Desktop Entry、SVG、AppStream 和自身许可文件。[RPM 配方](../../packaging/rpm/isg.spec) · [核心与桌面依赖校验](../../scripts/check-package-split.py)

核心 RPM 的 License 字段为 `MIT AND ISC AND Unicode-3.0 AND Unicode-DFS-2016`。GUI RPM 的字段为 `MIT AND Apache-2.0 AND ISC AND Unicode-3.0 AND Unicode-DFS-2016 AND OFL-1.1 AND Ubuntu-font-1.0 AND Bitstream-Vera AND LGPL-2.1-or-later`。直接提取 RPM 数据后，项目 LICENSE、核心和图形依赖各自的 notices、核心的 Rust 库 notices 和 GUI 的 Wayland blur 协议 XML 均与源文件逐字节一致。DEB 构包同样按照包名安装 notices，并在各自的 `/usr/share/doc/<包名>/copyright` 中连缀项目许可、该包的第三方声明及 Rust 库全文。[RPM 配方](../../packaging/rpm/isg.spec) · [DEB 配方](../../packaging/deb/build.sh) · [随附许可文件](../../licenses)

独立读取 Ubuntu 24.04 两份 DEB 的 control 与 data 后，GUI 对核心的强依赖为 `isg (= 0.2.0-1)`。核心仅声明 libc6 2.28 或更高、libgcc-s1、adduser、init-system-helpers、systemd、udev。四件 ELF 的 SHA-256 与上表一致。两份 copyright 全文、各自 notices、补充文件及三件桌面资产均逐字节吻合。Ubuntu 的 `desktop-file-validate` 和 AppStream CLI 1.0.2 的 `validate --no-net --pedantic` 均退出 0，后者有一条 `releases-info-missing` 提示。[DEB 构包](../../packaging/deb/build.sh) · [桌面元数据](../../packaging/desktop/io.github.skywalkeramd.isg.metainfo.xml)

## 发行版运行记录

Ubuntu 24.04.5 精简整机使用内核 6.8.0-151-generic、glibc 2.39。保留 dpkg 默认文档过滤时，软件包中各项 notices 均逐字节通过校验，安装目录保留了含许可全文的 copyright。两个身份实读写权限正确，独立进程 18/18、已安装服务故障恢复 1/1、额外 systemd 用例 2/2 均通过。0.1 配置及未确认启动槽迁移、独立增删 GUI、核心卸载和重新安装均通过。该机还用相同四件 ELF 在 Xvfb 与 llvmpipe 上运行原生窗口，实测鼠标确认 225 W、键盘复位和服务端超时回滚至 225 W。[打包验收](../../scripts/test-package.sh) · [桌面实窗用例](../../tests/run-gui-e2e.sh)

三台完整 Rocky 虚拟机用同一对修订 RPM。每台上两个不同的非 root 账户分别连接受限的系统守护进程，均在已安装的 `/usr/bin/isg-gui` 渲染 48 个非单色帧，监控账户得到 `can_write=false`，管理员得到 `can_write=true`。所有窗口使用 Glow，选中模拟设备 `0000:21:00.0`。下列 UTC 区间包围两个窗口的整个会话，全机 `AVC,USER_AVC` 查询均为零条，审计均启用且 `lost=0`。[SELinux 实窗验证](../../packaging/selinux/check-client.sh) · [权限与审计记录](04-v02-cli-gui-security-audit.md)

| 完整 Rocky 整机 | glibc | 会话及窗口像素 | Mesa llvmpipe | 全机零 AVC 区间（2026-12-07 UTC） |
| --- | --- | --- | --- | --- |
| 8.10，内核 4.18.0-553.el8_10 | 2.28 | Xvfb/X11，1200 × 800 | LLVM 17.0.6，128 位 | 23:21:55–23:22:35 |
| 9.9，内核 5.14.0-741.22.1.el9_9 | 2.34 | Xvfb/X11，1200 × 800 | LLVM 22.1.8，256 位 | 23:18:52–23:19:50 |
| 10.3，内核 6.12.0-264.16.1.el10_3 | 2.39 | Mutter 原生 Wayland，1272 × 768 | LLVM 22.1.8，256 位 | 23:19:03–23:20:22 |

在 Rocky 8 安装核心及升级时，系统缺少 `libxkbcommon-x11`、`libXcursor`、`libXi` 与 `hicolor-icon-theme`。三件无头程序仍在升级后的系统上通过 18/18 个独立进程用例。随后安装 GUI 时，DNF 从 Rocky AppStream 正常解析并补齐这四包。模拟模式下，两项系统服务的活动进程均实测 `NoNewPrivs=1`、`Seccomp=2`、能力边界为零，守护进程和模拟器报告的两组 BDF/UUID 相同。单独增删 GUI 保留核心和两个运行中服务的 PID。[软件包验收](../../scripts/test-package.sh)

Rocky 8 已安装服务的 SIGKILL、`ExecStopPost` 及重新启动用例 1/1，额外 systemd 用例 2/2。随后移除核心，从空安装状态重装核心，再次移除。包拥有的程序、unit、udev 规则、模拟模板、桌面资产及策略模块按归属移除。`/var/lib/isg`、`/var/lib/isg-sim` 中已复核的配置、启动槽及设备状态保持，`isg-admin` 原组记录仍在。另放入 `/etc/isg` 的管理员配置也保持了内容、属主和模式。软件包安装至最终卸载的 23:14:40–23:32:21 UTC 全区间，按 `comm=isg-gui` 查询 AVC 和 USER_AVC 得到零条。[已装服务恢复](../../tests/run-installed-unit-e2e.sh) · [持久数据与移除验收](../../scripts/test-package.sh)

另一次 Rocky 8 验收从正在运行的正式 0.1 服务直接升级。管理员在 `/etc/systemd/system/isgd.service.d/` 放入持久模拟配置，待 0.1 守护进程确实返回两张设备后执行 DNF 升级。随后由新服务返回模拟模式身份，控制器与模拟器的主 PID 均已更换。将两个活动进程的 `/proc/<PID>/exe` 逐字节与各自的 0.2 发行 ELF 比对，两项均相符。最终卸载停止了两个服务，同时保留管理员 drop-in 的内容与 `0644 root:root`、设备状态文件及原 `isg-admin` 组记录。[模拟服务配置](../../packaging/systemd/sim.conf) · [RPM 脚本](../../packaging/rpm/isg.spec)

Rocky 10 首轮的独立进程用例全部通过，但 systemd 无法启动已安装的守护进程。该系统的 SELinux 策略先把 `/usr/sbin` 规范化为 `/usr/bin`，最初的文件上下文只覆盖前一条路径。修订包在两个路径都声明 `isgd_exec_t`。Rocky 9、10 对修订包完成真实 0.1 升级、GUI 增删、核心重新安装与移除。每台独立进程 18/18、已装服务强杀恢复 1/1、额外 systemd 用例 2/2。初轮的失败记录与上表修订包的零 AVC 区间分别留档。[文件上下文](../../packaging/selinux/isg.fc) · [首轮拒绝与复验](04-v02-cli-gui-security-audit.md)

### 发布矩阵的覆盖范围

| 环境 | 本地 0.2 审计与远端验证范围 |
| --- | --- |
| Ubuntu 22.04、26.04 | 本地核对过各自正式 0.1 升级包及其 unit/udev 路径。0.2 原生 DEB 构包、从对应 0.1 升级和整机 systemd 事务由发布工作流逐版执行。 |
| Rocky 8、9、10 官方容器 | 完整 Rocky 虚拟机的记录列在本节。官方容器复用 EL8 RPM，容器包事务有各自的发布 CI 作业。 |
| UBI 8、9、10 | 本地已查询九份公开仓库索引。三个 UBI 用户态的核心安装、升级、移除及桌面文件检查有各自的 CI 作业。 |
| 已注册完整 RHEL 8、9、10 | 本地无对应 Enforcing 整机记录。工作流需显式选择 `full_rhel`，并提供相应注册主机。 |

本地签收时尚无本次发行提交的远端矩阵结果，后续请按具体提交查看 CI 日志。0.1 的历史九系统结果只用于选择兼容性基线。[发布工作流](../../.github/workflows/linux.yml) · [0.1 历史记录](02-distro-abi-audit.md)

## UBI 依赖可用性

对 Red Hat 公开 x86_64 BaseOS、AppStream、CodeReady Builder 的九份 primary 索引，按各自 `repomd.xml` 给出的摘要校验下载内容，再检查每条 RPM 记录的 `provides`。UBI 8 的 4,018 条、UBI 9 的 2,878 条、UBI 10 的 1,723 条记录中，提供 `libxkbcommon-x11.so.0` 的包数均为 0。该结果随仓库更新可能变化，验收脚本会重新查询已启用的公开仓库。[Red Hat UBI 仓库与包范围](https://access.redhat.com/kb/4238681) · [UBI 验收入口](../../scripts/test-ubi.sh)

缺少该 provider 时，CI 对核心执行正常的安装、升级、独立进程测试和移除，并从未安装的 GUI RPM 提取可执行文件、桌面入口、SVG 和 AppStream 作逐字节比对。只有实际具备依赖的环境才能签收桌面安装和运行。已注册完整 RHEL 的 SELinux 验收另需对应的自托管整机。[包依赖与事务校验](../../scripts/test-package.sh) · [完整 RHEL 工作流](../../.github/workflows/linux.yml)
