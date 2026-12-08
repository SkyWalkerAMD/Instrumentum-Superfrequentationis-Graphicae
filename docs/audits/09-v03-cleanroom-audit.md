# ISG 0.3.0 公开工程净室与许可审计

**0.3.0 的公开源码、两次正式构建和四件原生安装包通过净室与许可复核。** 两次 Rocky Linux 8.10 构建生成了相同的四个 ELF，四件安装包内每个程序的字节都与两次构建对应。Rocky 8.10、9.9、10.3 和 Ubuntu 24.04.5 完成了实包验收。Rocky 8 完整窗口记录了十条逐项对应成功事务的 D-Bus 策略重载通知，受管运行、重启、稳态与显式停止四个窗口的原始 AVC、USER_AVC 和审计丢失均为零。[安全审计与显式停止](07-v03-security-audit.md) · [发行版与复现审计](08-v03-distro-repro-audit.md)

## 公开文件与来源

本轮源码复核覆盖 310 个普通文件，其中 7 个为隐藏配置与工作流文件。全部文件均为 UTF-8，CRLF 和单独的 CR 均为 0。对本次快照，已确认的工作站路径、个人账号、凭据、受限程序或厂商图稿拷贝均为 **0 项**。15 项合成对照通过。

两次编译与冷启动实包验收使用相同的 176 项 Rust 输入，SHA-256 为 `5a43b16678ac7533e978988244b43d99e12946736fc730964da02c9071979a23`。编译与打包输入之间的源码差异均属公开验收脚本、测试及其说明。逐文件比对确认，Rust、锁文件、构建配方、打包文件和许可公告均相同。[构建输入算法](../../scripts/rust_inputs.py) · [显式停止验收](../../tests/installed_provider_stop.py) · [整机审计验收](../../scripts/test-package-audit.py)

以 v0.2.0 发布的 239 个源码文件为基线。逐文件核对相对路径、类型、文件头、编码、换行和 SHA-256，包含隐藏 CI、Cargo 配置及忽略项。检查范围包括符号链接、硬链接、额外数据流、个人目录、网络与硬件标识、凭据、反编译器特征和长编码载荷。散布在隐藏目录、额外数据流和伪装源码中的合成反例均触发相应检查。带公网域名的邮箱只出现在核对过的第三方版权声明中。源码中的两种完整 GPU UUID 均可回溯到公开的模拟器拓扑。[上版净室审计](06-v02-cleanroom-audit.md) · [模拟器拓扑](../discovery/deep/14-virtual-hardware-simulator-spec.md)

安全审计第 114、115 行是两条原始记录。每行第 260 个字节均为 U+001D 字段分隔符，在文件中的零基字节偏移分别为 22,085 和 22,382。逐行回查原始审计查询输出，两条记录均唯一匹配，行摘要分别为 `8b06e0291de7cc66dfa41f705b643f584e46e21756f6105fb2dbd1db1f6b7735` 和 `5c5b6f14c0c316cc8c82c4e3fa2d5cd02d1384b16bf86e50e4a96f0379c9fcfa`。[安全审计与两条原始记录](07-v03-security-audit.md)

既有 35 份发现文档与向量、6 份历史审计逐字节保留。新增扫描向量含 46 个扫描用例和 7 个压力评估用例。四组电源 JSONL 均逐条声明合成来源，覆盖正常、单针过流、六针差值及断连。SDK 自定义的 31 字节 HID 描述符只有两个输入报告，负载分别为 14 字节和 2 字节。工作区中 Rust 的显式文件嵌入均解析到公开工程内。[扫描黄金向量](../discovery/deep/vectors/oc-scanner.json) · [四组合成电源输入](../../crates/isg-sim/fixtures/hid) · [被动 HID 描述符](../../crates/isg-plugin-sdk/src/hid.rs)

| 公开行为依据 | 在候选源码中核对的实现 |
| --- | --- |
| [OC Scanner 扫描机制](../discovery/deep/04-oc-scanner-mechanics.md) | 按设备回读测量量子，四个电压锚点插值，失稳回退四量子，独立压力评估显示上限为 90%。[求解器](../../crates/isg-scanner-engine/src/job.rs) · [插值](../../crates/isg-scanner-engine/src/curve.rs) |
| [Safeguard+ 协议与状态机](../discovery/deep/05-safeguard-protocol-and-fsm.md) | 每个插口分别比较有效针电流和针间极差。项目定义两种被动输入报告，电流和固件告警各自保留采集时间。[解码器](../../crates/isg-plugin-sdk/src/hid.rs) · [回放](../../crates/isg-plugin-sdk/src/replay.rs) |
| [遥测调度与总线](../discovery/deep/11-telemetry-scheduler-and-bus.md) | 采集时间、发布和回放游标分别处理，样本保留来源与有效期。[协议字段](../../crates/isg-protocol/src/v03.rs) · [回放时序](../../crates/isg-telemetry-bus/src/replay.rs) |
| [插件接口契约](../discovery/deep/12-plugin-interface-contract.md) | Linux 宿主和提供者验证对端身份，版本化会话传送已绑定测点。SDK 中的被动描述符及示例帧格式均有项目规格。[v2 规格](../V03-SCANNER-PLUGINS-SPEC.md) · [提供者](../../crates/isg-plugin-sdk/src/provider.rs) · [HID 插件手册](../PLUGINS.md) |

## Rust 依赖与版权声明

14 个工作区成员均继承项目 MIT 许可。新增的扫描引擎使用项目协议和 Serde，插件 SDK 还使用 serde_json、Tokio 及 Linux 上的 nix，两者的测试依赖也由工作区锁定。逐一重算全部 372 个 registry 原始包的 SHA-256，与 `Cargo.lock`、离线构建输入和上游清单核对。与 v0.2.0 相比，外部锁定包的名称、版本和摘要全部相同。[项目许可证](../../LICENSE) · [工作区](../../Cargo.toml) · [扫描器清单](../../crates/isg-scanner-engine/Cargo.toml) · [插件 SDK 清单](../../crates/isg-plugin-sdk/Cargo.toml)

| Linux x86-64 默认构建 | 普通和构建依赖中的外部 crate | 公告内去重许可正文 | 较 v0.2.0 的组件变化 |
| --- | ---: | ---: | --- |
| 三个无头程序 | 112 | 66 | 无增减 |
| 桌面程序 | 210 | 238 | 增加 33 个，含桌面通知使用的 zbus 依赖 |

两组共涉及 232 个不同外部 crate。逐项核对 Cargo 声明、上游文本与公告索引。合并两组的重复引用后，537 项来源涵盖 crate 内的许可、源码版权段、图形登记表、Wayland 协议和另从公开上游取得的许可文件。额外核对 Rust 1.100.1 标准库版权 HTML 的摘要，公开文本保留原文顺序的 1,675 个非空文本段以及 265 个预格式化区块。[核心依赖公告](../../licenses/CORE-NOTICES.txt) · [桌面依赖公告](../../licenses/GUI-NOTICES.txt) · [Rust 标准库公告](../../licenses/RUST-LIBRARY-NOTICES.txt)

## 字体、图稿与发行包

从两份独立 Rocky 8 构建归档分别读出四个完整 ELF、`BUILD-INFO` 和 `SHA256SUMS`。六件文件在两次构建中均逐字节一致。工作区 Rust 输入、Cargo 锁文件和构建配方的重算摘要与元数据吻合。四个 ELF 中，开发机路径、账号和凭据特征均为零命中。[发布配方](../../scripts/build-release.sh) · [双次构建检查](../../scripts/verify-reproducible.sh)

| ELF | 字节数 | 两次正式构建共同的 SHA-256 |
| --- | ---: | --- |
| `isgd` | 13,161,568 | `262bb7184f6a8562a21c4448aae449e220ae42d068954817fa1408a302e40891` |
| `isgctl` | 4,991,288 | `f55e10b8d0b33bf4fb87b6922f59aa10c1e8935ea48dd8f9e7c5f11ba89ec25b` |
| `isg-sim` | 3,938,784 | `cb0bdbab9d6e2e8185bcaaa16106edda8a151d2c5a9ebb9fba60aeb0cc748384` |
| `isg-gui` | 18,027,584 | `ac022b0113989d34d114aa213eb638da91b9a6f62535dd8d356d73e7ac1025e5` |

桌面 SVG 由项目的标题元素和五条路径构成，与 v0.2.0 的文件摘要一致。Rust 桌面入口使用项目图标。对 Linux 发布 ELF 搜索上游完整资源字节，GUI 各包含一份 Hack Regular、Noto Emoji、Ubuntu Light、emoji-icon-font 及 eframe 的备用 PNG，三个无头程序对五项资源均为零匹配。Hack 的公告含 Source Foundry MIT、DejaVu 公有领域和 Bitstream Vera 条款。Noto Emoji 使用 OFL-1.1，Ubuntu Light 使用 Ubuntu Font Licence 1.0，emoji-icon-font 使用 MIT。Noto 和 Ubuntu 的字体姓名表版权字段逐项见于桌面公告。[项目 SVG](../../packaging/desktop/isg-gui.svg) · [窗口入口](../../crates/isg-gui/src/main.rs) · [上游字体资源](https://github.com/emilk/egui/tree/44cdd653e2317d300fb8a6c9c36b03f23991e803/crates/epaint_default_fonts/fonts) · [字体与图形组件许可](../../licenses/GUI-NOTICES.txt)

对 Wayland 的 101 份协议 XML 逐一检查，其中 100 份带版权字段，均已收入公告。随包的 KDE 模糊协议与上游 XML 完全相同，保留 LGPL-2.1-or-later 标识。四件实包共 42 个普通文件。包内许可证、桌面图稿和可执行文件与各自发布输入一致。两个 DEB 的完整 `copyright` 均与项目许可、对应组件公告及标准库公告按配方生成的正文逐字节相同。两个 RPM 的许可标签均与配方一致，桌面 RPM 精确依赖同版本核心包提供标准库公告。[协议原文](../../licenses/wayland-blur.xml) · [RPM 配方](../../packaging/rpm/isg.spec) · [DEB 配方](../../packaging/deb/build.sh)

| 冷启动验收使用的原生包 | 普通文件 | 实包 SHA-256 |
| --- | ---: | --- |
| EL8 核心 RPM | 16 | `36c699da14a724007d09f96aada7621d9216170f738da528255049d1158c4685` |
| EL8 桌面 RPM | 7 | `05676c0ebbda7348322b07ebbce32a88d55c87c2c11e03f2ea3923cb295fc03e` |
| Ubuntu 核心 DEB | 12 | `88a0034035a80479810d459aa24eb30d09f4c4d54d6af55b758bade9bbf72af1` |
| Ubuntu 桌面 DEB | 7 | `a9ae268fe39b22e64fbfe804597520b7ed2eadf7356588ea8c48e49430538596` |

从 EL8 核心 RPM 中取出的 `isg.pp` 和旧版 NSS 兼容策略 `isg_v02_nss.pp`，均与 Rocky 原生编译所得模块逐字节相同。兼容模块的 SHA-256 与辅助脚本内记录的值相同。将这一摘要代入公开模板后，结果与实包脚本逐字节一致。[共享策略片段](../../packaging/selinux/v02-nss.inc) · [策略构建](../../packaging/selinux/build.sh) · [辅助脚本模板](../../packaging/selinux/v02-nss.sh)
