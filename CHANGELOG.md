# 版本变更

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
