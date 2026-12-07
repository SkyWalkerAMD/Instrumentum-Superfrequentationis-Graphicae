# ISG 0.2.0 公开工程净室审计

本次源码冻结共核查 **239 个文件**，覆盖隐藏 CI、工作区清单和锁文件、源码与测试、桌面图稿、文档、许可证及打包脚本。已确认的私有样本、反编译正文、商业皮肤或图像、工作站路径、个人登录信息和凭据泄漏均为 **0 项**。

## 检查范围与对照

从文件系统枚举所有项目路径，包含隐藏项和会被 Git 忽略的项。逐文件核对类型、文件头、编码、链接、额外数据流和 SHA-256，并扫描反编译地址与符号、长编码载荷、凭据、个人目录及本机标识。公开文件均为 UTF-8 文本，使用 LF。七项合成反例验证了扫描能发现忽略项、伪装成源码的二进制及额外数据流等异常。第三方版权署名核对到上游正文，项目发布地址和 AppStream 标识核对到公开仓库。Linux 安装路径、公开 NVML 接口、模拟设备标识和拒收规则均有对应的源码用途。[桌面元数据](../../packaging/desktop/io.github.skywalkeramd.isg.metainfo.xml) · [模拟器规格](../discovery/deep/14-virtual-hardware-simulator-spec.md)

重新读取 v0.1.0 发布源码包，其 184 个文件的路径和内容摘要与发布清单完全一致。本版保留这些路径，新增 55 个文件。35 份 discovery 文档和合成向量均与上版逐字节相同。前次私有材料的连续片段和数值比对覆盖当时的 183 文件快照。本轮对新增和变更文件使用公开来源、内容扫描和构建输入核对。[v0.1 净室终审](03-final-cleanroom-audit.md) · [桌面协议和设计规格](../V02-CLI-GUI-SPEC.md)

## 桌面设计与嵌入资源

原生窗口用 egui 的面板组织顶栏、宽屏侧栏、窄屏导航和六个视图，用 egui_plot 绘制曲线。项目在 Rust 中定义明暗配色、导航线条和控件状态。桌面 SVG 由标题及五条路径组成，窗口与侧栏使用同一套 64 × 64 程序化图形。工程内没有随附截图、位图、皮肤包或独立字体文件。[窗口布局](../../crates/isg-gui/src/app.rs) · [主题及窗口图标](../../crates/isg-gui/src/theme.rs) · [桌面 SVG](../../packaging/desktop/isg-gui.svg) · [egui 面板](https://docs.rs/egui/0.33.3/egui/) · [egui_plot](https://docs.rs/egui_plot/0.34.1/egui_plot/)

当前构建启用 egui 的 `default_fonts`。对照正式发行 ELF，桌面程序完整包含上游四个字体文件及 eframe 的备用 PNG。三个无头程序对这五项的完整字节匹配均为零。应用启动时显式传入项目自己的窗口图标。四种字体各有出处，Hack Regular 保留 MIT、DejaVu 公有领域和 Bitstream Vera 声明，Noto Emoji 使用 OFL-1.1，Ubuntu Light 使用 Ubuntu Font Licence 1.0，emoji-icon-font 使用 MIT。[桌面入口](../../crates/isg-gui/src/main.rs) · [上游默认字体](https://docs.rs/epaint_default_fonts/0.33.3/epaint_default_fonts/) · [桌面第三方声明](../../licenses/GUI-NOTICES.txt) · [发行 ELF 摘要](05-v02-distro-abi-audit.md)

## 许可证与发布输入

ISG 的 12 个工作区成员和原创图稿采用 MIT。分别重算 Linux x86-64 的普通依赖与构建依赖，核心三个程序合计 112 个外部 crate，桌面程序 177 个，两组有重叠。组件版本、Cargo 声明、版权正文和索引均与锁定的上游材料相符。声明另含 Unicode 数据、图形接口登记表和上游代码中的特定版权。Rust 1.100.1 标准库按工具链自己的通知另行提供，公开文本保留原始 HTML 的 1,675 个非空文本段和其中 265 个预格式化区块。[项目许可证](../../LICENSE) · [核心声明](../../licenses/CORE-NOTICES.txt) · [桌面声明](../../licenses/GUI-NOTICES.txt) · [Rust 标准库声明](../../licenses/RUST-LIBRARY-NOTICES.txt)

Wayland 的构建输入包括六个 crate 中的 101 份协议 XML，其中 100 份自带版权字段。KDE 的 `blur.xml` 标明 LGPL-2.1-or-later，winit 使用它生成的客户端接口。在优化版 GUI 中，用 ELF 重定位、接口版本和请求及事件数核到该文件的两个完整 C 描述符。其余 Plasma 协议的名称也可作为字符串留在二进制中。发行材料同时提供逐字节相同的 `blur.xml`、上游许可和生成来源。[KDE 协议源文件](../../licenses/wayland-blur.xml) · [GUI 第三方声明](../../licenses/GUI-NOTICES.txt)

将全树相对路径分别按正序和倒序送入公开源码打包程序，两次得到相同的压缩字节。逐成员核对了正文摘要、顺序、权限、属主和时间戳。逐文件清单及压缩包摘要在独立收据中保存，发布件可按同一算法复核。[源码打包程序](../../scripts/source-archive.py) · [发行说明](../../scripts/README.md)
