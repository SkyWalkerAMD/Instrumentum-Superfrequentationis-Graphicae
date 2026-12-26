# Linux 验收

普通回归使用 Bash、Python 3.6 或更高版本，以及目录中的 `isgd`、`isgctl`、`isg-sim` 与 `isg-compute-worker`。以 root 或具备 ISG 调参权限的测试账户执行。脚本在各自的临时目录新建设备状态和守护进程状态，通过独立进程的 Unix 套接字（v0.4 计算测试另经私有管道激活工作进程）验证回读。模拟设备的时间只随场景事件推进。

```sh
sudo env ISG_BINDIR=/path/to/bin bash tests/run-e2e.sh
sudo env ISG_BINDIR=/path/to/bin bash tests/run-e2e.sh six-pin-board-floor withdraw-deadline
```

每行输出一个 JSON 对象。各场景记录名称、状态与耗时，最后一行记录 `passed`、`failed`、`total` 和 `failed_cases`。任何失败使入口返回非零。选定场景时，合计仅涵盖这些场景。

| 可执行入口 | 观测范围 |
|---|---|
| `run-e2e.sh` | 535/570 自动作用域，620 缺 setter 或拒绝，双卡试用与丢回执，逐源遥测和 Scanner，六针阈值与三个限功率结果，Xid、高温、到期、启动重放、人工撤回、风扇所有权与独立清理。 |
| `run-systemd-e2e.sh` | PID 1 启动临时设备与控制单元，真实 SIGKILL 后等待清理屏障，核对恢复 PID 与二次零写。在专用系统 D-Bus 上验证具名 login1、可传递的 delay inhibitor 文件描述符、成对及重复的睡眠／唤醒、GPU 与 PSU 分阶段恢复。 |
| `run-installed-unit-e2e.sh` | 用于一次性包验收主机。要求正式 `isgd.service`、`isg-sim.service` 已经通过包附带的模拟后端配置启动。核对两个运行映像后向控制服务发送 SIGKILL，从独立设备记录检查正式 `ExecStopPost` 的 PID、两项写入、逐项回读和自动重启。 |
| `run-golden.sh [SOURCE_ROOT]` | 对有 Rust 源码的工作区，调用五套既有 Rust 测试并逐一匹配 89 个公开向量 ID。Cargo 使用锁文件和离线依赖缓存。每组输出已实跑的 ID 并按组计数。 |
| `run-gui-e2e.sh RELEASE_DIRECTORY` | 使用发布目录中的五个程序（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`，本入口驱动 CLI 与桌面端到端流程），逐项检查补全、JSON 和交互终端 watch、V/F 分组编辑及服务端预测、实际风扇写入、六针限功率、事务确认和到期恢复。在真实 X11 窗口核对三种会话的帧、像素、渲染器、设备与权限，并向窗口发送鼠标和键盘事件。 |
| `v03_e2e.py` | 需以 root 配合 `ISG_BINDIR` 及旧版客户端变量 `ISGCTL_V01`（官方 0.1.0 `isgctl`）、`ISGCTL_V02`（官方 0.2.0 `isgctl`）运行。覆盖 OC Scanner 四锚点求解／重试／取消／基线恢复、Safeguard+ 中断与离线回放、有界录制、受管 v2 提供者断连与定时 HID 隔离、离线 HID 场景、`accept` 模拟与硬件失配保护，以及已核验摘要的 0.1.0／0.2.0 客户端兼容。 |
| `v04_e2e.py` | 配合 `ISG_BINDIR`（含同目录的 `isg-compute-worker`）运行；可选设置 `ISG_V03_CTL`（官方 0.3.0 `isgctl`）与 `ISG_V04_CTL`（官方 0.4.0 `isgctl`），核验各自固定的 SHA-256 后附加历史客户端兼容用例。覆盖模拟 NVIDIA 与 AMD 绑定清单及逐卡遥测、`vram`／`interconnect` 压测完成、提前取消（保留部分已完成工作量且零误差）及客户端中途断连不中止任务、多厂商模拟 `accept --sim`（含 `--readonly` 与 AMD 路由）、模拟调参契约、`cli-v04-inventory-and-tuning`（`telemetry inventory`、`vf read\|write`、`amd-tuning read\|write` 端到端）、`v2-recording-and-offline-replay`（`record start --format v2` 与离线回放校验）、`sim-amdgpu-faults`（`overdrive_clamp`／`read_unsupported`／`write_unsupported`／`device_loss`／`generation_change`／`reset`）及 0.3.0／0.4.0 历史客户端兼容。 |
| `installed_provider_stop.py` | 由 `scripts/test-installed-provider.sh` 在已安装包的 Rocky 8 Enforcing 主机上通过 `observe`／`exercise` 子命令调用（需 `python3-dbus`、`dbus-monitor`、`stdbuf`）。核对停止 `isgd.service` 时通过系统 D-Bus 向 PID 1 发出 `StopUnit` 停止受管合成提供者（`isg-plugin-labpsu.service`）及 `JobRemoved`（`done`）证据。 |
| `test_check_systemd_units.py` | 静态门禁变异测试（Python `unittest`），核验 `scripts/check-systemd-units.py` 对 `isg-compute@.service`、`isg-compute.socket` 与 `compute-video-group.conf` 的列表重置、路径遮蔽、设备白名单与环境变量检查。 |
| `test_check_shader.py` | 静态门禁变异测试（Python `unittest`），核验 `scripts/check-shader.py` 对 `stress.comp` 与 `stress.spv` 的 SHA-256、SPIR-V 魔数／词对齐、零调试 opcode 与固定版本 `glslangValidator` 重编检查。 |
| `test_check_udev_rules.py` | 静态门禁变异测试（Python `unittest`），核验 `scripts/check-udev-rules.py` 对 `packaging/udev/70-isg.rules` 覆盖 NVIDIA（`0x10de`）与 AMD（`0x1002`）`0x03*|0x12*` 匹配、无权限篡改及被动 HID 规则完整性。 |
| `test_check_physical_gpu_receipt.py` | 实体 GPU 回执校验器回归测试（37 项 Python 3.6+ `unittest`），核验 `scripts/check-physical-gpu-receipt.py` 对 `docs/V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md` §5.3 模板实时提取、模式与跨字段不变量、隐私／PII 泄漏拦截及 Python 3.6 语法自检。 |
| `test_rehearse_release.py` | 离线合成夹具单元测试（Python `unittest`），覆盖 `scripts/rehearse-release.py` 与向后兼容封装 `scripts/rehearse-v04.py` 的 `--plan`、`--preflight` 正向／变异拒绝用例与 `native_pair()` 校验（含 `0.3.0 -> 0.4.0`、`0.3.0 -> 0.5.0` 与 `0.4.0 -> 0.5.0`）。 |

systemd 两个入口均须以 root 在 systemd 为 PID 1 的已启动 Linux 上执行。私有总线夹具另需 `dbus-daemon`、系统解释器 `/usr/bin/python3` 的 dbus-python 和 PyGObject；Rocky 8 对应 `dbus-daemon`、`python3-dbus` 和 `python3-gobject-base`。信号源与连接地址均限于临时私有总线。夹具会移除临时单元和运行目录。在 SELinux 主机上，私有夹具使用系统的通用服务域；正式包入口在标准路径核对已安装 `isgd_t`、`isg_sim_t` 的 Enforcing 运行。

桌面入口以普通用户在一次性 Linux 主机执行，需要非交互 `sudo`、`setpriv`、Xvfb、xauth、Mesa llvmpipe、libX11 和 libXtst。测试用 `setpriv` 为同一个非零 UID 的子进程分别设置监控和管理员附加组。若主机尚无 `isg-admin` 组，测试会临时创建该组并在结束时清除。设置 `ISG_PREVIOUS_CTL` 为原版 0.1 包解出的 `isgctl` 路径，可同时实测旧版能力枚举、状态和逐行订阅。Rust 视图测试通过真实 egui 输入事件检查曲线节点拖动和组选、预测线图例和试用入口。两个入口可分别运行。

```sh
cargo test --locked --offline -p isg-gui
bash tests/run-gui-e2e.sh /path/to/release
```

```sh
sudo env ISG_BINDIR=/path/to/bin bash tests/run-systemd-e2e.sh
bash tests/run-golden.sh
```

静态回归门禁、参数化演练与审计拒绝用例均为离线 Python 3.6+ 套件，无需构建发布件或启动虚拟机即可运行（同样接入 CI 的 `rust` 作业）：

```sh
python3 -B tests/test_check_systemd_units.py
python3 -B tests/test_check_shader.py
python3 -B tests/test_check_udev_rules.py
python3 -B tests/test_check_physical_gpu_receipt.py
python3 -B tests/test_rehearse_release.py
python3 -B scripts/test-package-audit-rejections.py
```

`scenarios.json` 随独立二进制套件携带[第 14 章](../docs/discovery/deep/14-virtual-hardware-simulator-spec.md)的三个场景，黄金入口还会核对其与章节原文的完整一致性。进程套件经 `watch` 校验 `sim-mixed-status` 的每一行，经 `isg-sim scanner` 校验 `sim-scanner-four-anchors` 的所有输出字段。systemd 套件校验 `sim-stop-post` 的两个阶段、四个写入／重放计数和两次独立观察。[第 13 章](../docs/discovery/deep/13-golden-test-vectors.md)

黑屏场景验证操作员从另一 CLI 撤回无头试用。屏幕状态须从显示端观察。同一风扇目标由外部再次写入时，夹具的独立观察日志可以识别另一调用者；服务的目标百分比读数与原值一致。实机的转速、显示和温度响应由硬件验收记录。
