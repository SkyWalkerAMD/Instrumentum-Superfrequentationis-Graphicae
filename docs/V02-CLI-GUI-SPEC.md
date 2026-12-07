# ISG 0.2 桌面与命令行协议

ISG 桌面程序面向监控多张 Linux GPU 的普通用户。选卡依据是完整 PCI BDF，配置文件同时匹配设备 UUID。硬件能力、设置、传感器来源、故障保护和回滚结果由守护进程提供。桌面进程只访问用户选择的文件和 ISG Unix 套接字。

## 进程与发行边界

| 组件 | 接口与权限 |
|---|---|
| `isgd` | 唯一的硬件控制入口。按每个已连接套接字的内核对端 UID、GID 和附加组判断写权限。写操作、模拟故障和保护告警确认都经过服务端授权。 |
| `isgctl` | 保留 0.1 命令、选项、JSON 结构及 watch 的逐行帧格式。使用同一套接字，离线文件编辑只修改显式给出的文件。 |
| `isg-gui` | 非特权 Linux 桌面程序。拒绝 UID 0，以及真实和有效 UID/GID 不一致的进程。使用 eframe 0.33.3、egui 0.33.3 和 egui_plot 0.34.1，启用 Glow、X11、Wayland 和内置字体。桌面入口直接执行应用，所有套接字通信在后台进行。 |
| `isg-sim` | 独立的模拟器进程，虚拟设备状态跨守护进程重启保存。场景通过正常守护进程路径重放。 |

核心包 `isg` 包含原有三个无头程序、服务定义、udev 规则及适用的 SELinux 策略。可选的 `isg-gui` 包精确依赖同版核心，安装桌面二进制、Desktop Entry、项目原创 SVG 和 AppStream 元数据。图形库依赖归入桌面包。两包共享 Rocky 8 原生 GNU 构建基线，CPU 目标为 x86-64-v2，最高导入符号为 GLIBC_2.28。Ubuntu 22.04、24.04、26.04 分别按本机 systemd 与 udev 路径生成 DEB。EL8 构建的 RPM 在 EL8、9、10 验收。

## 兼容与消息

0.1 的长度前缀、JSON-RPC 2.0 信封、正整数 ID、帧上限、未知参数检查、错误码及所有现有方法保持原协议。新增方法在 [desktop.rs](../crates/isg-protocol/src/desktop.rs) 声明，复用 [设备身份](../crates/isg-protocol/src/device.rs)、[曲线模型](../crates/isg-protocol/src/engine.rs) 和 [样本结构](../crates/isg-protocol/src/telemetry.rs)。旧客户端的响应结构保持一致。未支持新方法的旧服务可继续使用原有 CLI 命令，GUI 在无法确认身份时关闭写入入口。

| 方法 | 参数 → 返回 | 行为 |
|---|---|---|
| `whoami` | `EmptyParams → WhoAmI` | `can_write` 来自本连接的实际内核凭据，`effective_role` 为 `administrator` 或 `monitor`，`sim_mode` 来自守护进程的启动模式。客户端请求不能设置这些字段。 |
| `telemetry-delta` | `DeltaParams → TelemetryDelta` | 游标为 `bus_epoch, frame_seq`，限于同一选卡和连接。首读、纪元改变或游标超出保留范围时返回 `reset=true` 和完整选择集。增量只返回变更样本和删除键。相同游标允许空结果。沿用原 watch 推流。 |
| `vf-preview` | `VfPreviewParams → VfPreview` | 预览恰好 256 点，返回逐点电压、目标频率和现有 NVML 规划器产生的 `plan.predicted_mhz`、误差、偏移、可选锁帽和钳位说明。规划完全只读。原 `vf.plan` 的点数范围和格式沿用 0.1。 |
| `watchdog-status` | `DeviceParams → WatchdogStatus` | 报告事务、阶段、守护进程同一时间域的观测值、截止时间和非负剩余毫秒。空事务对应空截止时间。超时恢复由守护进程执行。 |
| `safeguard-detail` | `DeviceParams → GuardDetail` | 分连接器报告六路可缺失电流、固件状态、时效、策略及绑定；列出设备功率下限、默认功率、已生效保护上限和按时序排列的事件。 |
| `safeguard-ack` | `DeviceParams → GuardDetail` | 有写权限的操作者确认已看到告警，记录事件。激活的约束继续由保护引擎执行，新事件需要再次确认。 |
| `bootguard-status` | `DeviceParams → BootGuardStatus` | 指定设备的开机槽位、维护模式、待确认事务和启动抑制状态。 |
| `sim-scenario` | `ScenarioParams → ScenarioResult` | 仅对有写权限的模拟连接开放。返回 BDF、场景及已执行步骤数。硬件模式拒绝，模拟动作经过同一套事务、风扇、遥测和供电保护引擎。 |

场景名为 `thermal-cycle`、`pin-imbalance`、`stale-telemetry`、`watchdog-timeout`、`external-fan`、`driver-mix`。`isg_sim::scenario_steps(scenario, &device)` 按顺序提供 `Vec<SimFault>`。守护进程在各步之间更新虚拟时钟、轮询设备并发布可观察到的结果。看门狗场景使用真实的模拟设置试用及超时恢复，电流不平衡使用六针实际输入和已有应急功率算法，外部风扇场景保留外部手动 77% 的所有权。

## 交互

主窗口使用项目自己的布局、主题、控件和图标。顶部始终显示 GPU 选择、连接状态、角色、模拟状态及待确认倒计时。只读身份提示管理员将桌面账户加入 `isg-admin` 并重新登录；离线或身份未确认时写入口保持关闭。`--readonly` 再收窄当前 GUI 会话。窗口从环境选择已有的 X11 或 Wayland 桌面会话；启动期间不启动提权程序。

| 视图 | 行为 |
|---|---|
| 主控台 | 根据实测能力设定核心/显存频偏、功率及温度范围。Power/Temp 联动和优先级是草稿编辑规则。设置试用、确认和复位使用 0.1 事务 RPC。频率、核心/热点/显存与逐颗温度、功耗、风扇、降频原因分别显示来源、单位、时间及 stale。缺失数据保持缺失。 |
| V/F | 电压和频率双轴，256 点单点拖动、区间框选和相对位移、Flatten、缩放、平移及 L 键锁点。目标线与只读服务端规划线叠加。标明目标、预计有效曲线、最大和 RMS 误差以及任何钳位。合成起始曲线明确标记为模板，NVML 估算值使用独立图例。 |
| 风扇 | 每个风扇独立草稿和映射，节点可增删、拖动。显示线性/阶梯、迟滞带、强制刷新、零转速边界和实际所有者。设备上报自动、服务持有和外部手动状态分别显示。 |
| 保护与配置 | 16-pin 接头的六路电流、固件告警、软件阈值、保护前后功率及告警历史。显示 75% 默认功率受设备下限约束的结果。配置槽位支持导入、导出、试用、开机选择，写前校验 BDF 与 UUID。 |
| 模拟面板 | 服务报告 `sim_mode=true` 时显示，触发按钮同时要求写权限。 |

客户端采用有界队列、请求超时和自动重连。重新连接或切卡后重置服务端快照和增量游标，丢弃前一连接/设备的迟到结果。断线时不会重送调参命令。草稿按设备保存，变更 UUID 或设备代次后不得将旧草稿作用到新设备。每个遥测通道以完整 `StreamKey` 为键，保留有界历史；新鲜度由来源、纪元、采集时间、TTL、服务端 stale 和连接状态共同决定。虚拟时间使用服务端公布的时间域。

`isg-gui --socket PATH [--readonly] [--theme system|dark|light] [--smoke-frames N]`。Ctrl+F 打开 V/F，Ctrl+Enter 应用当前可操作草稿，Ctrl+R 对选卡复位，L 切换 V/F 锁点。冒烟模式在真实窗口完成指定帧数后退出，记录实际连接、设备和渲染器供测试核对。

## CLI 与模块接口

`isgctl whoami`、`vf preview --device BDF --curve FILE`、`vf import`、`vf export`、`fan preview`、`fan edit`、`safeguard ack --device BDF`、`sim-scenario --device BDF SCENARIO`、`watch --live` 和 `completions bash|zsh|fish` 是 0.2 的入口。原 `vf edit`、`vf plan`、`safeguard status` 和默认 watch 的行为保持原样。旧命令使用 `--json` 时不混入屏幕控制符或说明文字。终端实时模式退出后恢复光标及屏幕。

GUI 的 `client::Client::new(PathBuf, egui::Context)` 创建后台客户端，`pump(&mut Store)` 在 UI 帧同步消息。视图通过 `Store::request(key, method, params, write)` 入队，使用 `reply` / `take_reply` 处理当前设备响应，草稿调用 `set_dirty` / `dirty`。只读数据位于 `identity`、`devices`、`selected`、`status`、`history`、`telemetry`、`watchdog`、`guard` 和 `bootguard`。顶部调用 `widgets::status_bar(ui, store)`。各视图实现 `Default` 与 `show(&mut self, ui: &mut egui::Ui, store: &mut Store)`；Dashboard、VfEditor、FanEditor 各自提供 `apply(&mut self, &mut Store)`，Dashboard 提供 `reset`、`confirm`，VfEditor 提供 `toggle_lock`。

验收使用普通用户连接真实 `isgd --sim`，在 Xvfb、Mesa llvmpipe 上渲染窗口，覆盖只读与管理组身份、切卡、断线、曲线编辑、告警及事务超时。打包验收检查 ELF 版本、依赖和 CPU 基线，并实际执行 0.1 升级、两包独立安装、卸载和 SELinux Enforcing 检查。物理 GPU、PSU 的独立验收按 [硬件清单](HARDWARE-ACCEPTANCE.md) 记录。
