# ISG 控制与遥测规范

ISG 由 Linux 用户态守护进程、CLI、桌面客户端和可独立运行的虚拟设备组成。控制路径以物理卡 UUID 和完整 PCI 地址绑定。每次重新枚举或从睡眠恢复后更新代次并重新确认绑定。驱动版本只作记录，能力取决于实际可解析的入口及其在指定卡、时钟域、P-state、方向和权限下的返回。[逐项能力与实机验收矩阵](discovery/deep/15-revised-linux-feasibility.md)

本文记录 v0.1／v0.2 基线控制与遥测规范；后续版本的协议增量另见：[0.2 CLI 与桌面协议](V02-CLI-GUI-SPEC.md) · [0.3 扫描、插件和验机协议](V03-SCANNER-PLUGINS-SPEC.md) · [0.4 GPU 遥测、调参与计算任务协议](V04-GPU-COMPUTE-SPEC.md)

## 进程与套接字

`isgd` 默认用动态 NVML，服务地址为 `/run/isg/isgd.sock`，状态目录为 `/var/lib/isg`。命令行支持 `--socket PATH` 和 `--state-dir DIR`。显式 `--sim` 改连 `--sim-socket PATH`，默认 `/run/isg-sim/device.sock`。`isgd --recover-fans` 可由 systemd 在独立进程中执行，使用同样的运行模式、状态目录与后端路径，检查遗留风扇和试用所有权。受信任的配置决定硬件后端。设备观察接口只在测试侧使用。

`isgctl` 支持全局 `--socket PATH`、`--json` 以及 `probe-caps`、`status`、`watch`、`apply`、`confirm`、`reset`、`vf`、`fan`、`safeguard`、`profile`、`sim-inject`。只读命令可直接按机器输出筛选卡。`probe-caps`、`status`、`watch` 的 `--device BDF` 可选，`watch --count N` 在 N 个事件后退出。普通用户可观察和离线计算，root 及内核确认属于 isg-admin 的命令对端可变更设备。RPC 不接受客户端自报身份。所有写入及恢复经过同一台卡的控制协调器。

## 控制协议

0.2 保留 0.1 的套接字协议、方法、字段与错误码。新增的身份、增量遥测、256 点 V/F 预览、看门狗、供电保护、启动状态及模拟场景方法使用同一信封。CLI 仍可通过原有命令连接 0.1 服务。GUI 要求服务确认本连接的身份后才允许写入。连接或设备代次变化时，客户端重新获取快照、能力和游标。[0.2 CLI 与桌面协议](V02-CLI-GUI-SPEC.md) · [CLI 与桌面手册](USER-GUIDE.md)

每帧以四字节大端无符号正文长度起始，正文是 1–65,536 字节 UTF-8 JSON。RPC 版本为 2.0，请求 id 为正整数。拒绝重复 JSON 键、过深嵌套、未知方法、未知输入字段、错误数量或类型。一次失败的请求单独返回错误；丢失请求边界的连接关闭。限制并发连接和慢读等待。watch 应答后通过 JSON-RPC 通知逐帧发布，支持读端取消。内部插件连接遵守来源、握手代次、时间基准、长度和权限合同。[插件协议](discovery/deep/12-plugin-interface-contract.md)

```json
{"jsonrpc":"2.0","id":1,"method":"probe-caps","params":{}}
```

JSON-RPC 错误码沿用 -32600、-32601、-32602 和 -32603。设备暂不可用为 -32001，拒绝为 -32003，不支持为 -32004，设备失联为 -32005，事务冲突为 -32009，样本陈旧为 -32010，超时为 -32011，回读失败为 -32012，I/O 失败为 -32013。类型及精确拼写见 `crates/isg-protocol`。守护进程独立拒绝畸形或未获准的请求。

## 单位、V/F 与保护

省略偏移 P-state 时选择自动作用域。若设备后端解析到现代 getter，则使用 P0 接口；缺少 setter 或实际调用被拒时，返回该结果。仅在确认现代 getter 缺席且该域有已发现的旧式能力时，自动使用全域偏移。显式指定的 P0 或其他 P-state 始终保持原作用域。线上数值 4294967294 表示待解析的自动选择，4294967295 表示旧式全域；能力、试用、回执和持久记录使用解析后的具体作用域。

服务边界使用 MHz、mV、mW、mA、摄氏度、整数百分比及 `CLOCK_BOOTTIME` 纳秒。所有量化、驱动响应和测点分别标注来源。现代分域偏移优先，旧式全域偏移只在相应能力和作用域可用时暴露。偏移与锁钟上限近似按每点偏差、最大绝对误差、平方和与可见精度报告。计划可列出硬件接受但缺少精确回读的上限。严格事务对无法恢复或核验的字段在提交前给出明确结果。独立数据流的过期判定为 `now >= collected + ttl`，错误和缓存复用保留真实采集时刻。

PSU 每插口独立绑定，对同一插口有效的六针按最大值和极差分别作严格越限检测。一般读取与固件告警各自计时。保护只可收紧已有功率帽，并以设备范围和可实现步长检查，动作后核验配置回读。冷却或告警消退时保留已经施加的较低上限。多扇独立登记所有权，正常退出和异常退出分别有恢复路径。[供电保护](discovery/deep/05-safeguard-protocol-and-fsm.md) · [风扇控制](discovery/deep/06-fan-control-exact-fsm.md)

当前 `isg-sim` 为供电保护提供逐针电流和固件告警。真实 NVML 后端的外置 PSU 通道返回无数据。普通外设插件的遥测用于展示。接入实体 PSU 的保护路径还需实现并验证该设备的只读 HID 适配器，核实每个插口的绑定、单位、时间和固件状态。

## Rust 组件协作接口

公共参数和返回记录由 `isg-protocol` 提供。引擎中的工作状态可保持私有。下表的接口名供同一工作区的调用方使用。

| 组件 | 工作区接口 |
|---|---|
| isg-nvml-loader | `Nvml::open() -> IsgResult<Nvml>` 初始化和持有 NVML。`unsafe Nvml::symbol<T>(&self, name: &[u8]) -> IsgResult<libloading::Symbol<'_, T>>` 的调用者使用公开 NVML C ABI 的准确签名。`Nvml::has(&self, name: &[u8]) -> bool` 只探测导出。具名常量和 C 表示只来自公开开发文档。 |
| isg-nvml-hal | `GpuBackend: Send` 的必需方法是 `devices(&mut self) -> IsgResult<Vec<DeviceCaps>>`、`read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting>`、`write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()>`、`readings(&mut self, bdf: &PciBdf, bus_epoch: u64, now_ns: u64) -> IsgResult<Vec<Reading>>`。可选方法为 `psu(&mut self, bdf: &PciBdf, now_ns: u64) -> IsgResult<Option<PsuFrame>>`、`inject(&mut self, bdf: &PciBdf, fault: &SimFault) -> IsgResult<()>`、`virtual_now_ns(&self) -> Option<u64>`。`RealGpu::open() -> IsgResult<RealGpu>` 采用真实 NVML。`apply_transaction(&mut dyn GpuBackend, &ApplyParams) -> IsgResult<ApplyReport>` 对每次设置分步回读及补偿。 |
| isg-sim | `VirtualHardware::open(dir: &Path, family: &str, driver: u32) -> IsgResult<VirtualHardware>` 返回实现 GpuBackend 的持久虚拟设备，同目录重新打开可以观察独立于服务进程的设备状态。首次建立时才采用画像。生产者由独立的 `isg-sim serve --socket PATH --state-dir DIR --driver 570` 进程持有。`VirtualClient::connect(socket: &Path) -> IsgResult<Self>` 通过私有 Unix 套接字实现同一 GpuBackend，供 isgd 和独立恢复进程使用。`isg-sim inspect --socket PATH` 独立观察状态和有序操作日志。 |
| isg-vf-engine | `edit(curve: &mut VfCurve, operation: &VfEdit) -> IsgResult<()>` 支持离线编辑。`approximate(curve: &VfCurve, device: &DeviceCaps, pstate: u32) -> IsgResult<VfPlan>` 返回计划、误差与可送出的设置。 |
| isg-fan-engine | `FanController::new(policy: FanPolicy, caps: FanCaps) -> IsgResult<Self>`，`tick(&mut self, temp_c: f64, now_ns: u64, force: bool) -> IsgResult<Option<Setting>>`。每通道独立缓存上次请求与温度。 |
| isg-safeguard-engine | `Safeguard::new(policy: SafeguardPolicy) -> IsgResult<Self>`，`observe(&mut self, frame: &PsuFrame, now_ns: u64, caps: &PowerCaps, current_mw: u32) -> IsgResult<Option<u32>>`。返回需要写入并验证的功率帽。看门狗另向服务发出撤回待确认事务的动作。 |
| isg-telemetry-bus | `TelemetryBus::new(epoch: u64) -> Self`，`ingest(&mut self, reading: Reading, now_ns: u64) -> IsgResult<()>`，`snapshot(&mut self, now_ns: u64) -> TelemetryFrame`，`reset_epoch(&mut self, epoch: u64)`。插件输入须经独立接入点验证身份、会话、单位和来源。 |
| isg-config | `ConfigStore::open(dir: &Path) -> IsgResult<Self>`，按卡保存配置与确认记录，在任何首次写入和自动补偿前分别持久登记。与服务共享的事务、配置和风扇恢复接口见本文件下一节。 |

服务独占调参串行队列。批量输入先检查重复字段及整个请求的类型、范围和身份，保存需变更字段的前值。事务只补偿本次仍可认领的写入。新保护限额优先于旧配置。失联、无法验证以及被其他控制者改写都以单独结果上报。仅驱动成功回执的锁钟请求不能构成配置频率或实际时钟的回读证据。

## 持久状态与控制权

`Trial` 同时保存完整的设备身份、事务号、系统启动标识、单调截止时间、候选设置和可恢复的前值。`ConfigStore` 按卡保存 TOML，用同目录临时文件、文件同步、原子重命名和目录同步写入。未知的未来版本保留供排查。所有文件名由经过验证的 BDF 和限定字符的 Profile 名产生。

| 调用 | 契约 |
|---|---|
| `put_profile(&self, p: &Profile)`、`get_profile(&self, bdf: &PciBdf, name: &str)`、`list_profiles(&self, bdf: &PciBdf)` | 返回类型分别为 `IsgResult<()>`、`IsgResult<Profile>`、`IsgResult<Vec<Profile>>`。加载时核对 UUID、PCI 位置和代次。 |
| `set_startup(&self, bdf: &PciBdf, name: Option<&str>)`、`startup(&self, bdf: &PciBdf) -> IsgResult<Option<String>>` | 选择需要在启动和恢复时重新核验的 Profile。设置操作返回 `IsgResult<()>`。 |
| `set_maintenance(&self, bdf: &PciBdf, enabled: bool)`、`maintenance(&self, bdf: &PciBdf) -> IsgResult<bool>` | 持久只读旁路在普通写入、启动重载和自动补偿之前检查。 |
| `begin_trial(&self, trial: &Trial) -> IsgResult<()>`、`trials(&self) -> IsgResult<Vec<Trial>>` | 首次设备写入前登记，每张卡只容许一个未决候选。枚举包含需继续核验的部分补偿。 |
| `confirm(&self, identity: &DeviceIdentity, transaction: &str, boot_id: &str, now_ns: u64, verified: bool) -> IsgResult<()>` | 仅在截止前、身份和事务相符、全部必需回读成立时确认。已确认请求的重复回执保持幂等。 |
| `claim_recovery(&self, bdf: &PciBdf, transaction: &str) -> IsgResult<bool>`、`finish_recovery(&self, bdf: &PciBdf, transaction: &str, restored: bool) -> IsgResult<()>` | 先核对回退值。仍需补偿时先持久消耗一次自动写入预算。只有返回 true 才能发起该组写入；未核实恢复时记录可供维护的未决状态。 |
| `own_fan(&self, owner: &FanOwner)`、`owned_fans(&self) -> IsgResult<Vec<FanOwner>>`、`release_fan(&self, bdf: &PciBdf, index: u32)` | 接管前记录 UUID、BDF、通道及预期目标。释放到自动并尽可能回读后移除。进程被强杀后由同一个服务单元的 ExecStopPost 独立打开持久状态。两个写操作返回 `IsgResult<()>`。 |

可信 Xid 故障、设备丢失、高温、试用到期和睡眠准备都会使未确认的配置进入恢复路径。操作者看到黑屏时，可从另一终端执行 `isgctl reset --device <BDF>` 撤回试用。若无法操作，试用到期会自动恢复。若主机先重启，服务启动时会恢复遗留试用。无头 NVML 后端只能报告它实际观测到的故障，显示器是否黑屏须由用户或独立设备确认。

已开始的试用沿用原截止时间。回滚失败保留现场状态。重复启动不会重复消费同一次补偿。确认后的配置启动重放仍需单独的试用与回退目标。真实设备缺少可读恢复值时，以具体能力以及请求和回读的差别告知操作者。

风扇试用首先恢复它开始前的策略，再处理服务退出时应交还的通道。如果服务最初从设备自动接管、先设 50%、试用期间设为 60%，恢复进程先核对本次试用，再认领原有服务记录并交回自动。若进入服务前已有外部手动设置，独立清理保留该控制权。仅有目标值相等无法辨别另一控制者重写同值。持久登记、设备重新绑定和服务内排他用于确认本服务的写入链。实机验收须记录外部控制器是否已经停用；可观测的冲突、失配或无法确认的恢复都要保留诊断与未决记录。

## 只有驱动回执的锁钟上限

默认 V/F 提交经过严格预检。仅对一次由操作者发起的 V/F 试用，显式选择 `accept_driver_ack_and_default_reset` 可在独占设备上附加无法精确回读的锁钟上限。调用方接受以驱动默认锁钟策略作为恢复目标。先持久登记上限和恢复意图，再提交可精确验证的必需偏移及可选上限。应答分别报告偏移回读、上限请求、驱动接受状态以及精确策略回读是否可得。上限接受失败触发撤回；即使驱动接受，服务也不可把瞬时时钟填写为策略回读。试用到期或服务异常退出时，依据持久所有权执行一次默认复位，并区分复位回执与已验证恢复。启动 Profile 使用严格路径。用户可用的精确策略提供者上线后，严格路径可直接收回两项配置读数。

配置确认会结束该次试用。若上限只有驱动接受回执，单独的持久所有权记录继续绑定服务会话、GPU 身份以及默认复位授权。正常停服或异常退出后的独立清理先核对身份，再持久占用一次复位机会。驱动接受复位且策略依旧不可读时，保留“复位已接受、精确状态未知”的结果。后续清理只复核已有证据。这个生命周期属于 ISG 的 Linux 产品合同。Windows 侧可独立核验的是编辑态锁、Apply 提交以及用户显式 Reset。[V/F 锁点与保存](discovery/deep/03-vf-curve-exact-math.md)

## 软件验收

五套黄金向量以实际运算和状态转换逐例核对，来源、输入和期望结果位于 [向量索引](discovery/deep/13-golden-test-vectors.md)。独立设备服务、程序退出、D-Bus、跨源新鲜度与注入执行按 [模拟器规格](discovery/deep/14-virtual-hardware-simulator-spec.md) 验收。每项硬件签收需附驱动、设备、权限、基线、返回值与恢复回读。[实机验收](HARDWARE-ACCEPTANCE.md)
