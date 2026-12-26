# Instrumentum-Superfrequentationis-Graphicae

ISG 是 Linux 上的 GPU 监控与控制工具。普通用户可以从桌面或终端查看多张卡的温度、频率、功率、风扇和供电告警。管理员可通过同一守护进程试用设置、确认结果或回滚。可用的调节范围取决于当前 GPU 与驱动实际提供的接口。

最新正式版本为 **[v0.4.0](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/tag/v0.4.0)**；当前源码树处于 **`v0.5.0` 预发布筹备阶段（未发布／未打标签）**，已合入发布后第一阶段（运行时、协议与安全对齐）与第二阶段（SELinux `isg 1.3`、打包卫生、多厂商实机 `accept` 与 CI 门禁）整改及参数化演练支持，详见[0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)。0.4.0 起按设备绑定读取 GPU 遥测，使用独立计算进程做可取消的压力测试，每次测试均记录计划最小工作量、完成量、数据差异和终止原因。安装 0.4.0（或从本源码树构建的 0.5.0 预发布）核心包后，可在源码根目录运行 `bash docs/examples/sim-v04.sh` 体验模拟设备上的完整与提前取消两条路径。[0.4 GPU 接口](docs/V04-GPU-COMPUTE-SPEC.md) · [0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md) · [无卡演示](docs/examples/sim-v04.sh)

0.3.0 支持四锚点 OC Scanner、外部遥测插件、被动 HID 输入和 JSONL 录制回放。没有 NVIDIA 显卡或数字电源也可以使用随包模拟器跑完整扫描、验机和告警回放。当前公共 NVML 后端的扫描能力为 `unsupported`。实体 HID 接入需要绑定具体设备，由 systemd 限定设备权限和系统调用。实体 GPU 的可逆调参和具体电源型号的被动输入需分别现场验收。[无卡演示](#无卡体验) · [实体 HID 接入条件](docs/PLUGINS.md#实体-hid-的接入条件) · [实机验收](docs/HARDWARE-ACCEPTANCE.md)

| 安装选择 | 内容 | 适用场景 |
|---|---|---|
| `isg` | `isgd`、`isgctl`、`isg-sim`、独立的 `isg-compute-worker`、systemd 单元和 udev 规则。RPM 另含 SELinux 策略。 | 无头服务器、SSH、自动采集、GPU 压测、无卡模拟 |
| `isg` 与 `isg-gui` | 同版本核心包，加上原生 Glow 桌面程序、应用菜单入口和图标。 | X11 或 Wayland 桌面、V/F 与逐扇曲线编辑 |

## 安装与升级

在同一发布页下载 `SHA256SUMS` 和所选包，确认校验输出中每个待安装文件均为 `OK`。Ubuntu 22.04、24.04、26.04 各用对应的 amd64 DEB。EL 8、9、10 共用在 Rocky 8 构建的 x86_64 RPM。发行程序以 x86-64-v2 和 glibc 2.28 为基线。发行版自身的 CPU 要求仍适用。以下下载与安装命令面向最新已发布正式版 **v0.4.0**；如从本源码树自行构建 `0.5.0` 预发布包并参与验证，请参阅[0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)。[发布下载](https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases)

Ubuntu 在下载目录执行，按需选择无头或桌面安装命令。

```sh
. /etc/os-release
core="./isg_0.4.0-1_ubuntu${VERSION_ID}_amd64.deb"
gui="./isg-gui_0.4.0-1_ubuntu${VERSION_ID}_amd64.deb"

sha256sum --check --ignore-missing SHA256SUMS
sudo apt install "$core"          # 无头
sudo apt install "$core" "$gui"   # 桌面
```

Rocky Linux 或已配置发行版依赖仓的 RHEL 可使用 DNF。如果升级前仍要运行旧版 0.2 读取基线，或准备回退到 0.2，请先核对主机的 NSS 配置和旧版兼容策略。[EL 的 NSS 兼容策略](docs/USER-GUIDE.md#el-的-nss-兼容策略)

```sh
core=./isg-0.4.0-1.el8.x86_64.rpm
gui=./isg-gui-0.4.0-1.el8.x86_64.rpm

sha256sum --check --ignore-missing SHA256SUMS
sudo dnf install "$core"          # 无头
sudo dnf install "$core" "$gui"   # 桌面
```

**从 0.3.0 或 0.4.0 升级**时，先用 `isgctl --json status` 核对各卡，结束未确认的试用，记录服务使用的套接字、后端及 `whoami` 返回的权限。然后执行上面的安装命令（若安装本地构建的 `0.5.0` 预发布包，将包文件名替换为对应 `0.5.0` 产物）。已安装 `isg-gui` 的主机应在同一包管理器事务中升级两个包，桌面包精确依赖同版核心。若需在运行中的主机手动降级至低于 `0.4.0` 的版本（如 `0.3.0`），须在包管理器事务开始前先停止 `isg-compute.socket` 并确认所有 `isg-compute@*.service` 实例已退出；从 `0.5.0` 预发布包回退至 `0.4.0` 不会触发 `< 0.4.0` 清理钩子并保持计算单元存活（详见[打包与验收](docs/V04-PACKAGING.md)与[0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)）。安装完成后，可用以下命令核对版本、连接身份、设备与服务恢复情况。

```sh
isgctl --version
systemctl is-active isgd.service
isgctl --json whoami
isgctl --json probe-caps
isgctl --json status
```

核对 `sim_mode`、设备身份、已有配置槽位和设置回读与升级前一致。0.1／0.2／0.3 客户端可继续连接 0.4+ 守护进程使用既有功能；扫描、v2 插件和录制命令需要 0.3 及以上客户端，按设备绑定 GPU 遥测与独立压测命令需要 0.4 及以上客户端（`0.5.0` 新增的 `telemetry inventory`、`vf read|write`、`amd-tuning read|write`、`record start --format v2`、`watchdog-status`、`profile status`、`sim-inject --amd-scenario`、`stress --binding`、`accept --readonly`/`--stress-work`/`--stress-timeout-ms` 等子命令与参数需匹配 0.5 客户端）。安装与升级保留 `isg-admin` 组、专用计算系统账户及主组 `isg-compute`、设备数据 `/var/lib/isg` 和模拟设备数据 `/var/lib/isg-sim`。单独移除桌面使用 `sudo apt purge isg-gui` 或 `sudo dnf remove isg-gui`。[打包及状态目录说明](scripts/README.md)

## 无卡体验

在 Linux 安装 **0.4.0**（或从本源码树构建的 **0.5.0** 预发布）核心包和 Python 3，使用已经重新登录的 `isg-admin` 账户。在源码根目录运行下面第一条命令，可在私有套接字启动模拟设备和 `isgd --sim`，完成按设备绑定的 NVIDIA／AMD 模拟遥测读回，并运行独立计算压测的完整完成与提前取消两条路径；第二条命令则覆盖四锚点 OC Scanner、JSONL 录制、`accept --sim` 与合成 HID 帧验证并打印离线输出目录。若通过 `ISG_BINDIR` 使用本地源码构建的二进制，请在拉取或构建前设置 `umask 022`（确保工作目录、父目录及 `isg-compute-worker` 均不可被同组或其他用户写入），且不要以 root 直接运行普通用户可写的构建产物。[0.4 命令行用法](docs/V04-CLI.md) · [0.4 守护进程运行说明](docs/V04-DAEMON.md)

```sh
bash docs/examples/sim-v04.sh
bash docs/examples/sim-v03.sh   # 可选：体验 0.3 起支持的扫描、录制与合成 HID 流程
```

使用已运行的隔离模拟服务时，在同一终端设置 `ISG_SOCKET="$run/control.sock"` 并导出，随后可直接运行以下两条。验机报告的 `passed` 和每一步的 `outcome` 给出本次结果。HID 管道可单独运行，只需核心包。

```sh
export ISG_SOCKET="$run/control.sock"   # $run 来自隔离模拟器示例
isgctl --json accept --sim
isg-sim hid-replay --scenario six-pin-imbalance | isgctl --json plugin verify-hid-replay -
```

[手动启动隔离模拟器](docs/USER-GUIDE.md#启动隔离模拟器) · [四锚点扫描与结果导入](docs/OC-SCANNER.md) · [插件开发与被动 HID](docs/PLUGINS.md) · [录制、离线回放与桌面告警](docs/USER-GUIDE.md#录制与离线回放)

## 首次连接

在装好 NVIDIA 驱动，或启用 Linux `amdgpu` 内核驱动的 AMD GPU 主机启动服务（0.4 起支持通过 `amdgpu-sysfs` 进行无 NVML 依赖的只读 GPU 遥测，并按驱动实际暴露提供只读调参回读；实体 AMD 写入仍为 `unsupported`）。只读查询和桌面启动均在普通账户下执行。无卡主机可以直接运行[隔离模拟演示](docs/USER-GUIDE.md#启动隔离模拟器)。

```sh
sudo systemctl start isgd.service
export ISG_SOCKET=/run/isg/isgd.sock
isgctl --json whoami
isgctl probe-caps
isgctl watch --live
```

桌面从应用菜单或终端运行 `isg-gui`。只观察时可用 `isg-gui --readonly`。左上方按完整 PCI 地址选卡，首先核对设备身份与连接角色。管理员分配调参权限可执行 `sudo usermod -aG isg-admin "$(id -un)"`，然后退出整个桌面会话并重新登录，用 `isgctl --json whoami` 确认 `can_write`。图形程序以普通用户身份运行。

## 从源码运行

Linux 上安装 Rust GNU 工具链和原生链接器（最低支持 Rust 版本 MSRV 为 **`1.89.0`**，CI 并行 `msrv` 作业对其进行编译校验；正式可复现发布在 Rocky 8 使用 Rust `1.100.1`）。只构建无头工具时指定四个包（包含独立的计算压测工作进程 `isg-compute-worker`）。构建桌面需要 X11、Wayland、XKB 与 GL 的开发库，可参照工作流中的 Ubuntu 或 Rocky 安装清单。

```sh
cargo build --locked -p isgd -p isgctl -p isg-sim -p isg-compute-worker
cargo build --locked -p isg-gui
cargo test --locked --workspace
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
```

[CLI、桌面与模拟演示](docs/USER-GUIDE.md) · [版本变更](CHANGELOG.md) · [控制协议](docs/SPEC.md) · [0.2 桌面协议](docs/V02-CLI-GUI-SPEC.md) · [0.3 扫描、插件和验机协议](docs/V03-SCANNER-PLUGINS-SPEC.md) · [RPM、DEB 与离线构建](scripts/README.md) · [测试与静态门禁](tests/README.md) · [实体回执校验器](scripts/check-physical-gpu-receipt.py) · [黄金用例](docs/discovery/deep/13-golden-test-vectors.md)

[0.4 GPU 与计算协议](docs/V04-GPU-COMPUTE-SPEC.md) · [0.4 守护进程](docs/V04-DAEMON.md) · [0.4 CLI](docs/V04-CLI.md) · [0.4 桌面](docs/V04-GUI.md) · [0.4 NVIDIA](docs/V04-NVIDIA.md) · [0.4 AMD](docs/V04-AMD.md) · [0.4 计算工作进程](docs/V04-COMPUTE-WORKER.md) · [0.4 打包与验收](docs/V04-PACKAGING.md) · [0.4 四机最终产物复验](docs/V04-FOUR-MACHINE-REVERIFICATION.md) · [0.4 实体 GPU 验收方案](docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) · [0.4 发布后整改设计](docs/V04-POST-RELEASE-REMEDIATION-DESIGN.md) · [0.4 交接与净室审计](docs/audits/10-v04-handoff-and-cleanroom-audit.md) · [0.5 预发布说明](docs/V05-PRERELEASE-NOTES.md)

ISG 原创代码、桌面设计和图标使用 MIT 许可证。发行包保留第三方代码、协议数据和内置字体各自的许可与版权声明。[项目许可证](LICENSE) · [核心包第三方声明](licenses/CORE-NOTICES.txt) · [桌面包第三方声明](licenses/GUI-NOTICES.txt) · [Rust 标准库声明](licenses/RUST-LIBRARY-NOTICES.txt)
