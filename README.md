# Instrumentum-Superfrequentationis-Graphicae

ISG 是 Linux 上的 GPU 监控与控制工具。普通用户可以从桌面或终端查看多张卡的温度、频率、功率、风扇和供电告警。管理员可通过同一守护进程试用设置、确认结果或回滚。可用的调节范围取决于当前 GPU 与驱动实际提供的接口。

| 安装选择 | 内容 | 适用场景 |
|---|---|---|
| `isg` | `isgd`、`isgctl`、独立的 `isg-sim`、systemd 服务和 udev 规则。RPM 另含 SELinux 策略。 | 无头服务器、SSH、自动采集、无卡模拟 |
| `isg` 与 `isg-gui` | 同版本核心包，加上原生 Glow 桌面程序、应用菜单入口和图标。 | X11 或 Wayland 桌面、V/F 与逐扇曲线编辑 |

## 安装与升级

在同一发布页下载 `SHA256SUMS` 和所选包，逐个核对 `sha256sum`。Ubuntu 22.04、24.04、26.04 各用对应的 amd64 DEB。EL 8、9、10 共用在 Rocky 8 构建的 x86_64 RPM。发布程序以 x86-64-v2 和 glibc 2.28 为基线。发行版自身的 CPU 要求仍适用。[发布下载](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases)

Ubuntu 在下载目录执行，按需选择无头或桌面安装命令。

```sh
. /etc/os-release
core="./isg_0.2.0-1_ubuntu${VERSION_ID}_amd64.deb"
gui="./isg-gui_0.2.0-1_ubuntu${VERSION_ID}_amd64.deb"

sudo apt install "$core"          # 无头
sudo apt install "$core" "$gui"   # 桌面
```

Rocky Linux 或已配置发行版依赖仓的 RHEL 可使用 DNF。

```sh
core=./isg-0.2.0-1.el8.x86_64.rpm
gui=./isg-gui-0.2.0-1.el8.x86_64.rpm

sudo dnf install "$core"          # 无头
sudo dnf install "$core" "$gui"   # 桌面
```

从 0.1.0 升级时先结束未确认的试用，再直接安装 0.2.0 核心包。包管理器会保留状态目录和 `isg-admin` 组，可随后安装同版桌面包。单独移除桌面使用 `sudo apt purge isg-gui` 或 `sudo dnf remove isg-gui`。卸载核心后，设备与模拟器的持久数据分别保存在 `/var/lib/isg` 和 `/var/lib/isg-sim`。

## 首次连接

在装好 NVIDIA 驱动的主机启动服务。只读查询和桌面启动均在普通账户下执行。无卡主机可以直接运行[隔离模拟演示](docs/USER-GUIDE.md#启动隔离模拟器)。

```sh
sudo systemctl start isgd.service
isgctl --json whoami
isgctl probe-caps
isgctl watch --live
```

桌面从应用菜单或终端运行 `isg-gui`。只观察时可用 `isg-gui --readonly`。左上方按完整 PCI 地址选卡，首先核对设备身份与连接角色。管理员分配调参权限可执行 `sudo usermod -aG isg-admin "$(id -un)"`，然后退出整个桌面会话并重新登录，用 `isgctl --json whoami` 确认 `can_write`。图形程序以普通用户身份运行。

## 从源码运行

Linux 上安装 Rust GNU 工具链和原生链接器。只构建无头工具时指定三个包。构建桌面需要 X11、Wayland、XKB 与 GL 的开发库，可参照工作流中的 Ubuntu 或 Rocky 安装清单。

```sh
cargo build --locked -p isgd -p isgctl -p isg-sim
cargo build --locked -p isg-gui
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

[CLI、桌面与六种模拟演示](docs/USER-GUIDE.md) · [版本变更](CHANGELOG.md) · [控制协议](docs/SPEC.md) · [0.2 桌面协议](docs/V02-CLI-GUI-SPEC.md) · [RPM、DEB 与离线构建](scripts/README.md) · [硬件验收](docs/HARDWARE-ACCEPTANCE.md) · [黄金用例](docs/discovery/deep/13-golden-test-vectors.md)

ISG 原创代码、桌面设计和图标使用 MIT 许可证。发行包保留第三方代码、协议数据和内置字体各自的许可与版权声明。[项目许可证](LICENSE) · [核心包第三方声明](licenses/CORE-NOTICES.txt) · [桌面包第三方声明](licenses/GUI-NOTICES.txt) · [Rust 标准库声明](licenses/RUST-LIBRARY-NOTICES.txt)
