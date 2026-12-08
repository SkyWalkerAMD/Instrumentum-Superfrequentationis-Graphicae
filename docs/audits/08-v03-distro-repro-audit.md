# 0.3.0 发行版与可复现构建审计

Rocky Linux 8.10 上两次干净构建生成了逐字节相同的四个 ELF。用同一组 ELF 打成的核心包与桌面包，在 Rocky 8.10、9.9、10.3 和 Ubuntu 24.04.5 上完成了从正式 0.2.0 升级、回退及卸载。Rocky 9 和 10 的原始 AVC、USER_AVC 均为零。Rocky 8 全程记录 0 条 AVC 和 10 条系统 D-Bus 策略重载通知，逐条对应成功的策略事务。受管、重启、稳态和显式停止四个窗口的原始 AVC、USER_AVC 及审计丢失均为零。

## 原生构建与 ABI

两次构建从同一个冻结快照解包，分别使用不同绝对路径的源码、全新 Cargo 目标目录和构建临时目录。在 Rocky 8.10 上以原生 `x86_64-unknown-linux-gnu` 工具链执行 `--locked --offline`。`rustc` 和 Cargo 均为 1.100.1，GCC 为 8.5.0。本地构建输入归档 SHA-256 为 `560bb456d41bdffa741a2c6214aaf87c6228390119174d0e875d143a7cfa59bd`。从快照内容独立重算得到 Rust 输入 SHA-256 `5a43b16678ac7533e978988244b43d99e12946736fc730964da02c9071979a23`，与两份 `BUILD-INFO` 相符。[双构建门禁](../../scripts/verify-reproducible.sh) · [输入摘要算法](../../scripts/rust_inputs.py)

原生门禁逐一执行 SHA-256 核对和 `cmp`。独立审计从两次构建留存的实际文件再次逐字节比较四个 ELF、`BUILD-INFO` 和 `SHA256SUMS`，并分别从原始 RPM 和 DEB 中取出程序核对。表内两次构建共享同一个结果。

同源 Rocky 8 质量日志中，按 Cargo 的 51 个顶层目标分别取最终结果，工作区测试 353 项通过、2 项忽略。另行执行的特权状态目录测试通过 1 项、隔离账户插件测试通过 10 项。既有黄金向量 89 项与扫描向量 53 项均通过。

| 文件 | 字节 | SHA-256 | 最高版本的导入 glibc 符号 |
| --- | ---: | --- | --- |
| `isgd` | 13,161,568 | `262bb7184f6a8562a21c4448aae449e220ae42d068954817fa1408a302e40891` | `statx@GLIBC_2.28` |
| `isgctl` | 4,991,288 | `f55e10b8d0b33bf4fb87b6922f59aa10c1e8935ea48dd8f9e7c5f11ba89ec25b` | `statx@GLIBC_2.28` |
| `isg-sim` | 3,938,784 | `cb0bdbab9d6e2e8185bcaaa16106edda8a151d2c5a9ebb9fba60aeb0cc748384` | `statx@GLIBC_2.28` |
| `isg-gui` | 18,027,584 | `ac022b0113989d34d114aa213eb638da91b9a6f62535dd8d356d73e7ac1025e5` | `statx@GLIBC_2.28` |

从四个 ELF 的程序头、动态段和 GNU 版本需求表核实，解释器均为 `/lib64/ld-linux-x86-64.so.2`。Rust 目标为 `x86-64-v2`，C/C++ 使用 `-march=x86-64 -mtune=generic`。四件 ELF 的 GNU notes 都没有标明最低 x86 ISA 等级。执行验证使用完整的 Rocky 8.10 QEMU Nehalem 客机，逐一检查八个在线 vCPU 的 v2 特性及 AVX、AVX2、BMI 等更高特性未公开。18 项跨进程回归全部通过，普通监控用户还在 Xvfb 下运行原生 Glow 窗口，llvmpipe (LLVM 17.0.6, 128 bits) 完成 1200 × 800 的 24 个非单色帧缓冲回读。[ELF 检查](../../scripts/inspect-elf.py) · [v2 客机检查](../../scripts/check-v2.sh) · [桌面回读](../../scripts/test-v2-gui.py)

## 0.2.0 桌面程序的差异

从 0.2.0 的 main、tag 发行归档重算所有 ELF 的 SHA-256，三个无头程序逐字节相同。两个 `isg-gui` 都是 14,453,040 字节，main 的 SHA-256 为 `cac2478b3fa6675cc4f68d2a4eec6b21daa28cb15dbee0d67ee455ca4ad1773d`，tag 为 `e29f2c0b424d61ddfa2a2cc37b2e8fc869c4b0b37692c75f78d60f228fcd90f3`。对整个文件逐字节比较，全部 44 个差异字节分布如下。偏移从各节起点以十进制计数，两端均包含在内。

| ELF 节 | 节内偏移 | 字节数 | 内容 |
| --- | ---: | ---: | --- |
| `.rodata` | 66678–66685 | 8 | `glx_bindings.rs` 所在构建临时目录的随机后缀 |
| `.rodata` | 66866–66873 | 8 | `glx_extra_bindings.rs` 路径中的同一后缀 |
| `.rodata` | 67087–67094 | 8 | `egl_bindings.rs` 路径中的同一后缀 |
| `.note.gnu.build-id` | 16–35 | 20 | 随链接内容改变的 GNU build ID |

0.3.0 的 rustc 包装脚本在实际编译参数中映射源码、Cargo 注册表、外置 vendor crate、临时和目标目录。三条生成绑定路径都能在本次 GUI 的字节中找到，目录前缀均为 `/usr/src/isg-target/`。发行构建固定 `SOURCE_DATE_EPOCH=1796601600`，关闭增量编译，并显式使用 GNU 链接器的内容型 SHA-1 build ID。目标目录键包含构建配方与 Rust 输入摘要，改变包装脚本后会使用新的构建目录。[编译器包装脚本](../../scripts/release-rustc.sh) · [发行构建](../../scripts/build-release.sh) · [Cargo 配置](../../.cargo/config.toml)

## 正式软件包内容

打包输入归档 SHA-256 为 `aa867eb6512bf32d0778f7de2ca738149545a0de21e845786c671cbd88ede353`。四台机器最终使用同一份冷启动验收快照，SHA-256 为 `bd6c957bbec2a151e8036c8f948ae8e3f85c18f74f4504cb617862be5df81ae5`。独立核对正式构建、打包及冷启动三份快照的 Rust 输入、锁文件与发行配方，三项摘要均相同。四台客机分别取得新的启动标识，并在验收后正常关机。最终四机汇总回执的 SHA-256 为 `124a9da9ca4555c71e08f38558b722f027be60b54fe9996b4dad2dc8da7ad8d5`。

| 本地实测包 | 核心 `isg` SHA-256 | 桌面 `isg-gui` SHA-256 |
| --- | --- | --- |
| Rocky RPM `0.3.0-1.el8.x86_64` | `36c699da14a724007d09f96aada7621d9216170f738da528255049d1158c4685` | `05676c0ebbda7348322b07ebbce32a88d55c87c2c11e03f2ea3923cb295fc03e` |
| Ubuntu DEB `0.3.0-1 amd64` | `88a0034035a80479810d459aa24eb30d09f4c4d54d6af55b758bade9bbf72af1` | `a9ae268fe39b22e64fbfe804597520b7ed2eadf7356588ea8c48e49430538596` |

独立读取 RPM 包头的硬、弱依赖和 DEB 的控制字段，核心包声明的 X11、Wayland、OpenGL、GTK、Qt 依赖均为零。DEB 核心只声明 `libc6 (>= 2.28)`、`libgcc-s1`、`adduser`、`init-system-helpers (>= 1.56)`、`systemd` 和 `udev`。三件无头 ELF 的 `DT_NEEDED` 与 Rocky 8 装载器列出的初始依赖闭包只含系统基础库。桌面包分别精确依赖 `isg(x86-64) = 0.3.0-1.el8` 和 `isg (= 0.3.0-1)`，并声明图形后端所需的运行库，拥有桌面入口、图标和 AppStream 文件。[拆包检查](../../scripts/check-package-split.py) · [RPM 配方](../../packaging/rpm/isg.spec) · [DEB 配方](../../packaging/deb/build.sh)

两个核心包都将同一份 `isgctl` ELF 装入 `/usr/bin/isgctl` 与 `/usr/libexec/isg/plugins/isgctl`。独立展开 cpio 和 DEB 数据归档后，两项都是 `0755 root:root` 的独立常规文件。实装检查进一步核对了不同 inode。EL 上普通 CLI 使用 `bin_t`，插件入口使用 `isg_plugin_exec_t`。四台主机均以专用普通身份实际运行 v2 提供者，核对进程可执行文件、UID/GID、零有效 capability 及 `NoNewPrivs=1`，并读到 16 个绑定的合成 HID 遥测源。[提供者安装测试](../../scripts/test-installed-provider.sh) · [入口标签](../../packaging/selinux/isg.fc)

## 跨发行版升降级、桌面与卸载

每台从正式发布的 0.2.0 核心和 GUI 开始。两对旧包内的程序已与原版 tag ELF 核对。0.2 写入的 200 W 配置和未确认启动项均经新、旧客户端重新打开，未确认的配置产生零次模拟设备写入。升级和回退保留了模拟器状态、管理员文件内容、`0640 root:isg-admin` 权限及原数字 GID。升级后在运行中增删桌面包，守护进程与模拟器的主 PID 均保持。每台分别通过 18 项跨进程回归、1 项已安装服务故障恢复和 2 项 systemd 用例。Ubuntu 的 14 项发行端到端用例也在同一冷启动源码快照与发行 ELF 上全部通过。[包事务](../../scripts/test-package.sh) · [持久配置测试](../../scripts/test-package-profile.py) · [发行端到端用例](../../tests/v03_e2e.py)

表中每种显示协议均由两个不同的普通账户各运行一次已安装 GUI，监控身份的 `can_write=false`，管理员身份的 `can_write=true`。十个窗口各用 Glow 与 Mesa llvmpipe 实际回读 48 个非单色帧。Wayland 用例取消 X11 显示变量并连接 Mutter 原生套接字。Rocky 列中的序号包围旧版兼容模块首次启用、安装旧包直到最终运行态卸载和策略移除的所有事务。原始计数包括区间内全机的两类记录。各台 Rocky 主机在完整事务开始与结束时的内核审计丢失计数均为零。[双身份实窗](../../scripts/test-installed-gui.sh) · [审计区间判定](../../scripts/test-package-audit.py)

| 整机 | 内核 / glibc | 每种协议两个身份的窗口 | 审计起止序号，AVC / USER_AVC |
| --- | --- | --- | --- |
| Rocky Linux 8.10 | 4.18.0-553.el8_10.x86_64 / 2.28 | Xvfb/X11 1200 × 800 | 853–1175，0 / 10 |
| Rocky Linux 9.9 | 5.14.0-741.22.1.el9_9.x86_64 / 2.34 | Xvfb/X11 1200 × 800 | 548–1416，0 / 0 |
| Rocky Linux 10.3 | 6.12.0-264.16.1.el10_3.x86_64 / 2.39 | Mutter/Wayland 1272 × 768 | 566–1293，0 / 0 |
| Ubuntu 24.04.5 LTS | 6.8.0-151-generic / 2.39 | Xvfb/X11 1200 × 800、Mutter/Wayland 1272 × 768 | 不适用 |

Rocky Linux 8.10 的原始记录中有 10 条策略重载通知，明确的访问拒绝数为 0。策略重载通知也计入原始 USER_AVC 总数。

此前一个候选版本使用的 Rocky 8 镜像在没有 ISG 包记录时已保留旧主策略，安装正式 0.2 核心时替换了它。该候选在整机审计区间 9641–10446 出现 12 条实际访问拒绝和 10 条策略重载通知。拒绝来自受限守护进程调用的 `systemctl` 读取 `environ`、`sched` 及查询文件系统属性。该候选未通过。受管插件单元改经 systemd 原生 D-Bus 调用后，从新构建产物重新执行上述整机验收。[受管单元实现](../../crates/isgd/src/plugins/unit.rs)

## Rocky 8 的策略通知与运行窗口

本次发布只为 Rocky 8 发行版系统 `dbus-daemon` 在策略装卸时写入的 `USER_AVC` 策略重载通知设置例外。核验包含系统总线服务的主进程、RPM 所属可执行文件及摘要、服务身份，以及每一次成功策略装卸的内核序号。该次完整原始日志的 SHA-256 为 `44dbb0c9679b8b2b741710df3668fd9526c238517030e81f4a8049941e0432a3`。

| 通知时间（UTC） | 通知审计序号 | seqno | 状态页 / 内核决策代次（前→后） | 对应策略事务 | 内核装载审计序号 | DNF 事务 / RPM 更新审计序号 | 事务起止审计序号 |
| --- | ---: | ---: | --- | --- | ---: | --- | --- |
| 2026-12-08T08:01:58.679Z | 915 | 2 | 0→2 / 1→2 | 装入旧版 NSS 模块 | 914 | — | 913–916 |
| 2026-12-08T08:04:04.247Z | 954 | 3 | 2→3 / 2→3 | 安装旧版核心主策略 | 953 | 20 / 955 | 917–957 |
| 2026-12-08T08:06:28.491Z | 962 | 4 | 3→4 / 3→4 | 升级至 0.3 主策略 | 961 | 21 / 969 | 960–971 |
| 2026-12-08T08:08:46.139Z | 974 | 5 | 4→5 / 4→5 | 撤下旧版 NSS 模块 | 973 | — | 972–975 |
| 2026-12-08T08:14:56.473Z | 1137 | 6 | 5→6 / 5→6 | 回退前装入旧版 NSS 模块 | 1136 | — | 1100–1138 |
| 2026-12-08T08:16:39.278Z | 1141 | 7 | 6→7 / 6→7 | 回退至 0.2 主策略 | 1140 | 26 / 1142 | 1139–1144 |
| 2026-12-08T08:19:03.964Z | 1154 | 8 | 7→8 / 7→8 | 移除旧版核心主策略 | 1153 | 28 / 1155 | 1150–1156 |
| 2026-12-08T08:20:58.448Z | 1159 | 9 | 8→9 / 8→9 | 撤下旧版 NSS 模块 | 1158 | — | 1157–1160 |
| 2026-12-08T08:23:46.392Z | 1163 | 10 | 9→10 / 9→10 | 独立安装 0.3 主策略 | 1162 | 29 / 1164 | 1161–1165 |
| 2026-12-08T08:26:20.980Z | 1172 | 11 | 10→11 / 10→11 | 移除独立安装的 0.3 主策略 | 1171 | 30 / 1173 | 1168–1174 |

下面按同一顺序给出原始 `USER_AVC`。每行是一个 JSON 字符串，可将 `\u001d` 解码回内核审计记录中的组分隔字节。

```jsonl
"type=USER_AVC msg=audit(1796716918.679:915): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=2)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717044.247:954): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=3)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717188.491:962): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=4)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717326.139:974): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=5)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717696.473:1137): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=6)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717799.278:1141): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=7)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796717943.964:1154): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=8)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796718058.448:1159): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=9)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796718226.392:1163): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=10)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796718380.980:1172): pid=778 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=11)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
```

下表四个窗口分别有独立的起止标记和审计丢失计数。服务重启后，在纯运行时窗口内持续采样 15.58 秒，控制器和提供者的进程身份保持稳定。该窗口中从内核读回的运行策略 SHA-256 为 `072c04906da5521d4102f795be942da728b77cc7b931634cc3a99d801dbb1f60`。[运行态策略检查](../../scripts/test-package-audit.py) · [实装插件运行](../../scripts/test-installed-provider.sh)

| Rocky 8 运行窗口 | 起止时间（UTC） | 内核审计起止序号 | 原始 AVC / USER_AVC | 策略装载 | 审计丢失 |
| --- | --- | --- | --- | ---: | ---: |
| 受管提供者 | 2026-12-08T08:11:35.397Z 至 2026-12-08T08:12:33.263Z | 1056–1087 | 0 / 0 | 0 | 0 |
| 服务重启 | 2026-12-08T08:11:36.656Z 至 2026-12-08T08:12:31.989Z | 1057–1086 | 0 / 0 | 0 | 0 |
| 重启后稳态 | 2026-12-08T08:11:59.283Z 至 2026-12-08T08:12:16.088Z | 1065–1077 | 0 / 0 | 0 | 0 |
| 显式 StopUnit 停止 | 2026-12-08T08:12:20.283Z 至 2026-12-08T08:12:24.289Z | 1078–1081 | 0 / 0 | 0 | 0 |

稳态前后已安装的 CLI 均报告提供者在线、绑定源计数为 16。合成回放在两个采样点均报告 `stale=true`。显式停止时，原控制器从启动插件时使用的同一系统总线连接发出 `StopUnit`，被挂起提供者的进程启动时间及 systemd invocation ID 均与启动后观察值一致。PID 1 对方法序号 183 返回作业 3423，并给出同一作业的 `JobRemoved(done)`。同一停止窗口内，PID 1 的 `SERVICE_STOP` 成功记录为审计序号 1079（2026-12-08T08:12:22.340Z）。[停止作业核验](../../tests/installed_provider_stop.py)

<details>
<summary>同批 ELF 首次 Rocky 8 运行的未闭合区间</summary>

首次运行使用的测试快照为 `aa867eb6512bf32d0778f7de2ca738149545a0de21e845786c671cbd88ede353`。同轮 Rocky 9、Rocky 10 和 Ubuntu 完成了包事务。Rocky 8 内核在启动时已经成功载入策略（审计序号 3）。包测试自 1874 开始，首次装入兼容策略的起点为 1934。夹具看到状态页从 0 变为 2，提前退出。此时尚未安装 ISG 核心或桌面 RPM。留存的截取范围截至序号 2096，包含 0 条 AVC 和 2 条 USER_AVC。原始日志缺少正式结束标记。最终四机验收重新冷启动，除状态页，还读取内核访问决策给出的实际策略代次，并对照每次成功装卸逐条核实。

| 通知时间（UTC） | 通知审计序号 | seqno | 内核装载审计序号 | 同期操作 |
| --- | ---: | ---: | ---: | --- |
| 2026-12-08T07:32:08.827Z | 1965 | 2 | 1964 | 首次装入旧版 NSS 模块 |
| 2026-12-08T07:34:45.674Z | 2002 | 3 | 2001 | 失败清理中撤下旧版 NSS 模块 |

```jsonl
"type=USER_AVC msg=audit(1796715128.827:1965): pid=762 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=2)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796715285.674:2002): pid=762 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=3)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
```

</details>

<details>
<summary>此前未通过的候选 b 的完整计数、十条通知及取证范围</summary>

完整日志 SHA-256 为 `5caaac843bd3abb8def553230cf6e9e285a95d1fa8076796cbc5dd1de9e975b0`。区间 9641–10446 内的 12 条 AVC 均为真实拒绝。在受限 `isgd_t` 中运行的 `systemctl` 四次读取 `init_t` 的 `environ`，四次读取 `sched`，另有四次对 `fs_t:filesystem` 请求 `getattr`。这些拒绝不在用户授权的系统 D-Bus 策略重载通知例外内。

另有 10 条原始 USER_AVC。其进程对应发行版系统 `dbus-daemon`，每条都能对应一次成功的内核 `MAC_POLICY_LOAD` 和同一审计序号的 root `load_policy` 写系统调用。下表六行有 DNF 事务起止时间及 RPM 数据库更新事件，四次独立的 NSS 模块操作只有当时的脚本顺序。旧候选仅记录总区间标记，缺少逐次装卸的内核 seqno 起止采样以及重启后的独立冻结策略运行窗口，因此这十条记录仍计入原始总数，旧日志不能签收修订版的例外门禁。[整机审计与事务关联](../../scripts/test-package-audit.py)

| 通知时间（UTC） | 通知审计序号 | 策略 seqno | 内核装载审计序号 | 同期策略操作及证据 |
| --- | ---: | ---: | ---: | --- |
| 2026-12-08T05:10:58.932Z | 9672 | 2 | 9671 | 旧版 NSS 模块首次装入，仅有脚本顺序 |
| 2026-12-08T05:14:21.765Z | 9674 | 3 | 9673 | 安装 0.2 核心，DNF 9，RPM 审计 9704 |
| 2026-12-08T05:18:00.770Z | 9814 | 4 | 9813 | 升级至 0.3 核心，DNF 10，RPM 审计 9823 |
| 2026-12-08T05:21:21.539Z | 9861 | 5 | 9860 | 升级后移除旧版 NSS 模块，仅有脚本顺序 |
| 2026-12-08T05:27:30.728Z | 10171 | 6 | 10170 | 回退前重装旧版 NSS 模块，仅有脚本顺序 |
| 2026-12-08T05:29:28.135Z | 10173 | 7 | 10172 | 回退至 0.2 核心，DNF 15，RPM 审计 10174 |
| 2026-12-08T05:31:51.794Z | 10217 | 8 | 10216 | 移除 0.2 核心，DNF 17，RPM 审计 10218 |
| 2026-12-08T05:33:45.946Z | 10290 | 9 | 10289 | 移除旧版后撤下 NSS 模块，仅有脚本顺序 |
| 2026-12-08T05:35:26.641Z | 10292 | 10 | 10291 | 独立安装 0.3 核心，DNF 18，RPM 审计 10293 |
| 2026-12-08T05:37:24.422Z | 10299 | 11 | 10298 | 移除独立安装的 0.3 核心，DNF 19，RPM 审计 10300 |

以下按上表顺序保留十条通知原文。每行是一个 JSON 字符串，`\u001d` 解码为原始审计记录的组分隔字节。

```jsonl
"type=USER_AVC msg=audit(1796706658.932:9672): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=2)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796706861.765:9674): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=3)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796707080.770:9814): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=4)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796707281.539:9861): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=5)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796707650.728:10171): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=6)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796707768.135:10173): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=7)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796707911.794:10217): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=8)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796708025.946:10290): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=9)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796708126.641:10292): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=10)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
"type=USER_AVC msg=audit(1796708244.422:10299): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=11)  exe=\"/usr/bin/dbus-daemon\" sauid=81 hostname=? addr=? terminal=?'\u001dUID=\"dbus\" AUID=\"unset\" SAUID=\"dbus\""
```

</details>

三台 Enforcing 客机在运行原版 0.2 前显式装入 `isg_v02_nss`，以适配发行版的 NSS 身份查询。Rocky 9 的前次诊断已在安装 0.3 之前记录到旧守护进程的 SSSD 目录 `search` 拒绝。正式 0.3 核心 RPM 随附该可选模块，安装脚本只加载优先级 200 的主模块 `isg`。复验时，升级后移除优先级 210 的旧版模块并重启 0.3 两项服务。三台客机取运行中内核策略快照时，均查到主模块已加载、兼容模块未激活，已安装主策略文件的 SHA-256 均与包内 `901e91617b32259bf3d187f8ef5e35d0632e8074a19c963e461339ac88a3652e` 相符。主动回退前才重新装入兼容模块，移除旧核心后再撤下，并核对模块和所有权记录已清理。[兼容规则](../../packaging/selinux/v02-nss.inc) · [升级操作](../USER-GUIDE.md) · [策略验收](../../packaging/selinux/check-client.sh)

最后各机单独重装 0.3 核心，在模拟控制器和模拟器都在线时执行移除。按 PID 和进程启动时间确认原进程退出，再检查 systemd unit、运行目录、服务和插件套接字、包拥有的文件、RPM 或 dpkg 数据库记录。三台 Rocky 的主策略也已撤下。管理员的配置、状态目录、文件标记和组记录仍通过内容与权限校验。[运行态卸载检查](../../scripts/test-package.sh)

另从正式 0.1.0 和 0.2.0 DEB 取出未经修改的 `isgctl`，两者都直接连接表内 0.3 `isgd` 并在模拟后端读取能力、状态、风扇和保护信息。两个客户端分别将功率从 240 W 试调至 200 W，重复请求获得同一结果，复位并独立读回 240 W。0.2 的 `whoami` 也读回管理员身份。

Ubuntu 以普通管理员身份执行了全部六项模拟验收。在没有 NVIDIA 设备的同一客机上切换到硬件模式后，能力探测报告 `backend_unavailable`，进程退出码为 1，后续四项均跳过。实体 NVIDIA 显卡的可逆调参与数字电源被动输入仍待实机验收。远端 main 与 tag 的产物比较以对应 CI 运行记录为准。[发行工作流](../../.github/workflows/release.yml) · [硬件验机](../HARDWARE-ACCEPTANCE.md)
