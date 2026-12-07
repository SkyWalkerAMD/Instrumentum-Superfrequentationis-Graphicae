# 11 · NVIDIA Linux 能力与 NVML 分支矩阵

四个驱动分支都提供设备识别、时钟读数、功率管理和按风扇索引操作的公开入口。最明显的迁移缺口出现在**由电压寻址的 V/F 节点**：Linux 可以重现编辑器的数学，公开 NVML 只能为支持的时钟域或性能状态设偏移、请求频率范围。另一个边界在显卡之外：Safeguard+ 的输入来自兼容电源的连接器，GPU 的瓦数无法区分六针如何分摊电流。[Windows 曲线](03-vf-curve-mechanics.md) · [Windows 供电保护](06-safeguard-plus.md) · [NVML 设备查询][Q] · [NVML 控制][C]

## 证据与分级

核验日期为 **2026-12-07**。Windows 依据取自 [02 接口](02-nvapi-usage-map.md)、[03 曲线](03-vf-curve-mechanics.md)、[04 调参](04-oc-control-pipeline.md)、[05 风扇](05-fan-control-fsm.md)、[06 供电保护](06-safeguard-plus.md)、[07 遥测](07-telemetry-and-mahm.md)。下表“W 实”表示**已证实（Verified by REA）**，“W 推”表示**部分推断（Inferred from config/strings/imports）**。02–07 对相关函数均未确认**受保护无法静态分析（Blocked by packer/obfuscation）**。列入 Windows 程序的路径不等于特定显卡已接受写入。Linux 判断为官方接口、变更日志与驱动支持清单的文档核验，本轮没有 Linux GPU 或电源的实机结果。

| 类别 | 本报告如何判定 |
|---|---|
| **A · 100% 原生等价** | 对已正确识别、暴露相应标准读数的物理 GPU，公开接口直接返回该行所定义的同种数据、单位或身份。100% 指该操作的语义。 |
| **B · 可软件算法等价模拟** | 明示输入、时序与输出定义后，Linux 进程可以重现这部分确定性行为。有关硬件采集、写入和失联后的物理效果独立分级。 |
| **C · 仅限特定驱动或硬件条件支持** | 除正常设备识别外，还依赖可写控件、特定产品/域、运行模式、权限或外部采集源；须按设备和操作分别验收。 |
| **D · Linux 驱动硬限制，原功能无法还原** | 在所核公开 Linux NVML 接口上，缺少实现该精确定义所需的观察量、写入口或语义保证。若另有公开的 X、操作系统或外设入口，单列能力和条件。这项结论限于所查版本及接口边界。 |

每一行仅给一个主判。驱动拒绝、缺少符号、权限不足、设备失联和有效零值是不同结果。NVML 批量字段读取的整体成功只表明至少一项填充，各字段仍各有自己的状态与采样时间。[初始化与错误处理][Init] · [批量字段查询][FieldQuery]

## 分支实情

对照 NVIDIA 自己随 nvidia-settings 发布的四个精确标签，另以 620.85.02 复核“590+”。表中“有”表示该版公开头文件有声明。没有对每块板卡、每个补丁版、每个用户态库的导出和写入做运行验证。【旧偏移】指 GPC、显存各自的 VF offset 及范围接口。【分域偏移】指 Get/SetClockOffsets，可指定时钟类型与 P-state，读出该组合的当前值与范围。

| 驱动样本 | 时钟控制 | 风扇、温限与遥测 | 对部署的实际区别 |
|---|---|---|---|
| **535.104.05** | 有旧偏移、GPU 锁钟、显存锁钟；无分域偏移声明 | 有风扇数量、目标百分比、逐扇设置/恢复、热传感器目标、温度阈值读写、设备显存温度字段；无 GetFanSpeedRPM 声明 | 支持设备表列有 RTX 4080/4090，未列 RTX 5080/5090。此版不能作为两代卡共用基线。[R535 头文件][H535] · [R535 设备表][Chip535] · [R535 手册][D535] |
| **550.90.07** | 与上述三类控制相同；仍无分域偏移声明 | 仍有逐扇操作、显存温度字段和阈值读写，未见具名 RPM 查询 | 此版设备表同样列 4080/4090，未列 5080/5090。公开入口的存在不表示桌面卡开放相应写权限。[R550 头文件][H550] · [R550 设备表][Chip550] · [R550 手册][D550] |
| **570.86.16** | 有旧偏移和分域偏移；统一接口自 R555 Production 引入 | 有 GetCoolerInfo、GetFanSpeedRPM、版本化温度查询。具名 RPM 自 R565 Production 引入，表示驱动预期转速 | 该 Linux 版已列 5080/5090 和 4090。此版 nvidia-settings 的时钟、风扇控制改经 NVML，可在 Wayland 上操作支持控件，部分写入需要提权。nvidia-smi 的传统图形核心电压栏在 R570 已固定为 N/A。[R570 头文件][H570] · [R570 设备表][Chip570] · [桌面发行说明][Release570] · [NVML 变更][Change] · [SMI 变更][Smi] |
| **590.48.01 及后续抽查 620.85.02** | 两个标签均有分域偏移；旧接口逐步弃用。文档还将旧的 Applications Clocks 列为弃用 | 两个标签均区分意图 RPM、目标百分比、热传感器与可选阈值；均未检出逐电压点读写、指定核心电压或整条可编辑固件风扇曲线的通用 NVML 入口 | 590.48.01 的设备表含两代示例卡。R590 的 workload power profile 是指定设备支持的工作负载功率策略，不能视为 Afterburner 的多控件 Profile；R580 已移除 SMI 的旧图形电压栏。中间补丁与以后分支仍需探测。[R590 头文件][H590] · [R590 设备表][Chip590] · [R620 头文件][H620] · [版本变更][Change] · [SMI 手册][Smi] |

NVML 给 GeForce 的公开支持范围与数据中心产品不同。物理设备、MIG 实例、vGPU、笔记本固件管理和被动散热卡不能共用一个能力表。驱动能识别某型号仅是第一步。对锁钟、限功率、手动风扇等写操作，应分别核查库符号、设备支持、当前权限、允许范围、写后策略读数和负载下实测结果；可读不推出可写。[NVML 产品支持范围][Ref] · [设备控制][C] · [NVIDIA SMI][Smi]

## 设备、时钟与调参

| Windows 能力与依据 | 主判 | Linux 对应行为及边界 |
|---|---|---|
| 物理 GPU 枚举、名称、PCI 地址、设备持久绑定（02/07 W 实） | **A** | NVML 枚举物理句柄并查询 UUID 和 PCI 域/总线/设备/功能号。索引用于本次遍历，重新枚举后以 UUID 或完整 PCI 地址重新关联。PCI 位置可在换槽后改变。[设备查询][Q] |
| 显示关联、逻辑设备及备用计算枚举（02 W 实） | **C** | DisplayActive 只描述 GPU 显示初始化状态，物理显示器可以未连接。每个输出到显示服务器的实际映射须结合 DRM、X 或合成器；MIG 句柄与整卡分别枚举。Windows 的备用枚举及模拟器路径不能证明 Linux 已发现真实设备。[显示与句柄查询][Q] |
| 查询、初始化、缓存、错误传播（02 W 实），模拟提供者（02 W 实） | **B** | 运行时按公开符号和设备能力建表，可分开驱动未装、函数缺失、不支持、无权限与失联；测试提供者须显式标识。Windows 中数千个已链接查询点不构成 Linux 所需接口数。[02 接口覆盖](02-nvapi-usage-map.md) · [NVML 初始化][Init] |
| 当前核心/显存频率、当前 P-state（02/04/07 W 实） | **A** | 分时钟域读 MHz，另读当前性能状态。可显示当前状态与支持集合。读到 P0 不产生进入或维持 P0 的控制权。[设备查询][Q] |
| 核心/显存有符号频偏、范围与回读（02/04 W 实） | **C** | 老分支分别查询 GPC 和显存偏移；新分支可按域、P-state 查询最小、最大与当前偏移再设置。仅对获准组合成立。需校对 MHz 与显示端显存有效速率的口径，不能跨域照搬倍率。[R535 头文件][H535] · [分域偏移][Offset] |
| 核心/显存绝对频率请求、按有效频率锁定（03/04 W 实） | **C** | GPU 锁钟限支持的 Volta 及之后产品，显存锁钟限支持的 Ampere 及之后产品，要求管理权限。可指定范围或相同上下限，驱动采用最接近期望档位，另行读取实际 MHz。部分产品的显存锁钟需延迟至设备重新初始化。具体上下文中原程序的 P-state 写入与强制保持该 P-state 也不能由一个频率请求推出。[锁钟及复位][C] · [生效时机][Smi] |
| 本地 V/F 编辑数学（03 W 实，显示默认值 W 推） | **B** | 给定同一组电压、基准频率、偏移，可重现至多 256 个编辑槽、视域/相邻点钳位、按电压线性或阶梯插值、选区同偏移/保留差值平移、锚点/两点插值、键盘步进、撤销及清零。UI 的 1 MHz 或下一个整十 MHz 是编辑步进。设备实际节点、量化和可写性另列。[03 曲线](03-vf-curve-mechanics.md) |
| 读出设备逐电压节点、逐点异量偏移、锁定电压点并读回原曲线（02/03 W 实） | **D** | 已核 NVML 偏移的寻址单位是时钟域或 P-state，锁钟单位是 MHz；均缺电压节点选择。离线曲线可保存，但通用后端无法从显卡填回基准点，也不能验证逐点提交。**Offset + Locked Clocks** 可在部分卡上逼近同一频率或功耗目标，无法证明同一电压、同一曲线或真实降压。两种锁点模式须分别标示支持状态。[03 曲线](03-vf-curve-mechanics.md) · [偏移][Offset] · [锁钟][C] |
| 写入绝对 Power Limit，读默认、上下限与实际策略（02/04 W 实） | **C** | NVML 的设备功率帽以 mW 读写，支持卡可获取默认、范围和当前限制。新式带作用域入口须选择 GPU，避免混入模块或其他电源域。**请求限额、实际执行限额、功率读数**分列，外部策略可能更严。GeForce、移动卡、vGPU 的可写性逐项试验。[功率控制][C] · [功率字段][PowerFields] |
| 功率百分比、功温滑块联动、校验/应用/复位（04 W 实） | **B** | 已知设备默认限额和合法范围，可换算绝对/相对百分比并限幅；功温联动按两侧默认值分段映射。可按原语义先功率后温限、按条件排列电压和时钟、写后逐项读回，复位使用对应软硬件默认。原入口无统一事务回滚。多卡逐个记录成功与拒绝，原设定值、读回策略和物理结果分别保留。[04 应用管线](04-oc-control-pipeline.md) · [设备控制][C] |
| 目标温度与温度阈值（02/04 W 实） | **C** | NVML 有按类型查询/设阈值的入口，nvidia-smi 可为支持设备设置允许范围内的 GPU target temperature。应先确认可写的是目标温度，以及该目标与所需 Windows 温限的实际热控效果。保护关机阈值、降频阈值、显存阈值和目标温度各有语义；可读阈值不能当成可改保护阈值。[温度设置][Target] · [GPU Target Temperature][Smi] |
| 原厂功率/热限制优先标志与仲裁（04 W 实，驱动内部仲裁待测） | **D** | NVML 功率帽与上述温度目标可分别发出；未见能提交同一个“功率优先/温度优先”位并读回的接口。调整请求顺序、缩小一侧限额或 workload power profile 都不会证明相同仲裁。[R590 公开接口][H590] · [R620 公开接口][H620] |
| 完整核心电压控制，含绝对 mV、百分比、强制恒压与任意降压（04 W 实/推） | **D** | 已核 NVML 缺少对任意 GPU 写上述设定、枚举全部电压轨和按指定电压锁定的通用入口。用频率上限降低功耗只能作为另一种策略，实测功耗下降也不能倒推出电压设定值。[R535 头文件][H535] · [R620 头文件][H620] |
| 特定 GeForce 过压偏移或读取核心电压（04/07 W 实；发行默认解锁 W 推） | **C** | 公开 **NV-CONTROL** 在支持的卡与 NVIDIA X 屏幕配置下提供 µV 口径的过压偏移及相应核心电压读数。该公开侧路不能承诺纯 Wayland/无头、任意降压或显存/辅助电压轨。SMI 的旧图形电压栏已弃用；机箱电源电压是另一测点。[NVIDIA X 选项][X] · [属性契约][NC] · [SMI 变更][Smi] |
| OC Scanner 开始、停止、恢复、相同校准结果（02 W 实） | **D** | 公开 NVML 没有对应扫描器会话、扫描恢复点和自动校准曲线协议。普通 CUDA 设备可在支持的 Linux 环境执行计算负载，负载测试与调参原语不足以重现该扫描器的判断及结果。[02 扫描器证据](02-nvapi-usage-map.md) · [R620 公开接口][H620] |
| NVAPI I²C/板载控制器、独立供电提供者（02 W 实） | **C** | NVML 没有通用图形卡 I²C/SMBus 事务入口。替代依赖板卡/内核实际暴露的设备、协议及访问权，外部 USB 电源采用另一条链。设备温度目标或总功率不代表已经获得同一寄存器或同一传感器。[08 底层依赖](08-ring0-dependency-surface.md) · [10 插件与外设](10-plugins-and-external-hw.md) · [R620 接口][H620] |

## 风扇与供电保护

| Windows 能力与依据 | 主判 | Linux 对应行为及边界 |
|---|---|---|
| 枚举、读目标、逐扇手动占空比、恢复设备自动（02/05 W 实） | **C** | 有逐扇数量、目标、范围、百分比与恢复默认接口。手动写会转交控制权，文档把逐扇写限定于支持的 Maxwell 或更新、带风扇离散产品。先核准有效索引与独立控制，再写并复查。NVML 文档还记载，无实体风扇对应的索引也可能返回成功。同步模式可对已暴露通道逐一发同一请求。[R535 风扇控制][D535C] · [逐扇写入][Fan] |
| 软件曲线、迟滞、多通道调度和正常释放（05 W 实） | **B** | 已取得同一温度输入和可写通道时，进程可重现最多 8 点线性/阶梯、端点限幅、升温更新、降温严格超过上次写请求温度的阈值、强制刷新和去重。原控制设置初值 5 秒，可选 100–60,000 毫秒；软件模式的 0–15 °C 降温迟滞与 1 秒风扇读回延时彼此独立。可共享时钟而各扇保存曲线/历史，原后端最多处理四个逻辑通道，Linux 以实际枚举及验证的通道为准。零速替代是请求交回自动；正常结束可请求归还，实际停转与否由设备决定。[05 状态机](05-fan-control-fsm.md) · [恢复策略][C] |
| 上传原样的可编程固件风扇曲线，退出后继续按该曲线运行（05 W 实） | **D** | NVML 可设手动目标或选默认策略，已核接口无通用三节点表上传及读取确认。进程持续写目标要求进程存活。强杀、驱动复位后恢复的物理保证在 Windows 侧也尚未证实；Linux 应在实机观察交接和复位事件。[05 状态机](05-fan-control-fsm.md) · [R590 头文件][H590] · [R620 头文件][H620] |
| PSU 的逐针电流、按连接器固件告警，和可执行的降功率闭环（06 W 实，默认选择 W 推） | **C** | 要有兼容电源/协议、获准读取的 USB HID、目标连接器与 GPU 的明确关联，以及该 GPU 可写可回读的功率帽。能否取得固件告警与能否降低 GPU 功率须分别报告。NVML 的板级瓦数或机箱级电源数据没有六路同一连接器电流的信息。[06 供电保护](06-safeguard-plus.md) · [MSI 配置说明][MSI] · [功率字段][PowerFields] |
| 基于六路读数的软件判定、等待/重触发及低功耗配置（06 W 实/推） | **B** | 输入就绪时可重现单针或针间差严格越限、按连接器去重、持续至延迟才动作、退出告警后重置触发条件。绝对 75% 或相对减 25 个百分点的目标须服从允许下限；低功耗预设未证实包含强制降压或告警后自动恢复原帽。读数失效、陈旧固件状态与一次动作失败须可辨。固件内部阈值仍待设备核实。[06 策略与复位](06-safeguard-plus.md) |

## 传感器、采样和 MAHM

| Windows 能力与依据 | 主判 | Linux 对应行为及边界 |
|---|---|---|
| 核心 GPU 温度、板载显存总量/已用量（07 W 实） | **A** | 标准 GPU 温度以 °C 返回，整卡显存信息按字节给出总量和使用量；界面可换算。采集温度与显示摄氏/华氏分开处理。GPU 温度本身不指示最热点。[温度与显存查询][Q] |
| GPU/显存控制器忙碌率（07 W 实） | **A** | 对暴露这组物理 GPU 计数器的设备，GPU 活动和发生显存读写的忙碌时间各有百分比。数据来自驱动采样窗；显存繁忙率与显存占用量分别展示。MIG 限制见下一行。[利用率查询][Util] |
| 编解码、进程引擎、总线及共享显存（07 W 实） | **C** | 编码器、解码器、部分产品上的逐进程活动/显存和 PCIe 吞吐各有入口。MIG 模式可令标准整卡利用率不可用。PCIe 吞吐与 Windows 总线忙碌率、GPU 帧缓冲与 Windows 每进程共享主存都需分开标识。缺少同口径来源时保留空缺。[设备查询][Q] · [SMI 利用率与 MIG][Smi] |
| 显存、板卡、供电和板载 VRM 温度（07 W 实，具体型号未测） | **C** | GetThermalSettings 可按设备支持的热目标返回 GPU、显存、板卡等项目；字段查询还可请求设备显存温度。实际返回目标与字段状态决定可见性。供电测点、板上 VRM 或有特定含义的结温须逐板确认；通用显存值不具备结温或最热颗粒的测点证明。[设备显存温度字段][MemT] · [热传感器查询][Therm] |
| 直接用 NVML 取得 RTX 40/50 GPU Hot Spot 与逐颗 GDDR7 温度（07 的 Windows 外部转入 W 实，具体板卡未测） | **D** | 已核公开 NVML 没有统一的热点身份、逐颗显存索引及同义温度输出。HWiNFO 的 Blackwell 支持属于 Windows 第三方提供者。若 Linux 另有能识别同一测点的板级或外部提供者，应按该卡单独列为条件能力；不可用第二个 GPU 温度或一项汇总显存温度冒充。[设备显存温度字段][MemT] · [07 提供者边界](07-telemetry-and-mahm.md) |
| 绝对功耗 W、相对功耗 %、供电拓扑（02/07 W 实） | **C** | NVML 读取整卡及相关电路功率，单位 mW。GetPowerUsage 在 Ampere（GA100 除外）开始的相应新设备返回约 1 秒平均值；GA100 与旧架构返回瞬时读数。支持时可另选明确的瞬时或平均字段。以瓦数除以声明的基准可得自定义百分比，原 Windows 相对读数有独立入口，尚未证实两者分母/采样时刻相同。各轨或各插口的数据需要对应提供者。[功耗采样][Power] · [功率字段][PowerFields] |
| 核心/辅助/显存电压轨（07 W 实） | **C** | 部分 X 配置可得上表所列的当前核心电压。没有核实适用于两代 GeForce 的 NVML 通用电压轨清单。专用 VRM/外部传感器需注明测点、单位和校准，电源输出电压不能替代 GPU 实际核心电压。[NV-CONTROL 属性][NC] · [08 依赖面](08-ring0-dependency-surface.md) |
| 限频原因和策略持续时间（02/07 W 实） | **C** | 支持设备可读取可用/当前事件位，将软件功率限制、软/硬热限制、空闲、同步提升、外部 power brake 等按各自定义展示。Windows 的“电压受限”未找到同义实时位；板级可靠性策略累计时间也不是该时刻的电压原因。任一标志均不能换算损失的 MHz。[时钟事件原因][Reasons] · [设备查询][Q] |
| 风扇目标百分比、RPM 与转子实况（05/07 W 实） | **C** | 百分比、请求目标、驱动报告 RPM 应单列。R570/R590 的 GetFanSpeedRPM 文档明确给出**预期转速**，堵转时会与实际转速不符。需要机械转速证明时必须有可校验的转速计。数据中心被动卡可能没有独立风扇。[RPM 语义][RPM] |
| 定时/交错轮询、缓存、缺值、单位与 GPU 快照关联（07 W 实/推） | **B** | 用户态可实现默认约 1 秒、分组轮值、例外源每轮采样、复用上次值及一轮发布时间。NVML 的字段时间或设备采样窗与本帧发布时间分列；接口拒绝/失联单列，Windows 部分路径的零值不能用作统一健康判断。显示帧率/帧时间需要图形呈现来源，NVML 编码器 FPS 只描述编码会话。[07 采样与缺值](07-telemetry-and-mahm.md) · [字段返回状态][FieldQuery] |
| MAHM 的发布行为与外部消费者（07 W 实） | **B** | Linux 共享内存或本地套接字能提供版本化快照、按源/设备枚举、单位、缺失状态、失效与重连。按源最近值组成的一帧不能自动变成同一硬件时刻。MAHM 读端、MACM 控制和 RTSS 叠加层分别处理；Windows 原有进程直接连入新 Linux 传输的二进制兼容性未经验证。[07 共享模型](07-telemetry-and-mahm.md) · [12 发行版约束](12-linux-distro-constraints.md) |

## 签收条件

- **只读遥测**记录 GPU UUID/PCI、精确驱动与库版本、设备/虚拟化模式、单位、来源、采样时刻或窗长、驱动返回状态。对 RTX 40、RTX 50 分别核对核心温度/热点、汇总显存温度/逐颗温度以及电压。型号列表只证明可识别。
- **一项写能力一次验收**。记录输入范围、请求值、写返回、驱动读回及负载下观察，分别检查多 GPU 部分成功、进程退出后所有权、驱动重置及下一次初始化。锁钟后频率接近目标不能签收为锁压成功。
- **外部告警**要能独立验证设备断连/缓存过期、插口到 GPU 的绑定、动作仅触发一次、拒写与恢复。没有逐针或原固件告警输入的主机只能提供通用功耗告警，不具备 Safeguard+ 的同源检测能力。

[H535]: https://github.com/NVIDIA/nvidia-settings/blob/535.104.05/src/nvml.h
[H550]: https://github.com/NVIDIA/nvidia-settings/blob/550.90.07/src/nvml.h
[H570]: https://github.com/NVIDIA/nvidia-settings/blob/570.86.16/src/nvml.h
[H590]: https://github.com/NVIDIA/nvidia-settings/blob/590.48.01/src/nvml.h
[H620]: https://github.com/NVIDIA/nvidia-settings/blob/620.85.02/src/nvml.h
[Chip535]: https://download.nvidia.com/XFree86/Linux-x86_64/535.104.05/README/supportedchips.html
[Chip550]: https://download.nvidia.com/XFree86/Linux-x86_64/550.90.07/README/supportedchips.html
[Chip570]: https://download.nvidia.com/XFree86/Linux-x86_64/570.86.16/README/supportedchips.html
[Chip590]: https://download.nvidia.com/XFree86/Linux-x86_64/590.48.01/README/supportedchips.html
[D535]: https://docs.nvidia.com/deploy/archive/R535/nvml-api/index.html
[D550]: https://docs.nvidia.com/deploy/archive/R550/nvml-api/index.html
[D535C]: https://docs.nvidia.com/deploy/archive/R535/nvml-api/group__nvmlDeviceCommands.html
[Change]: https://docs.nvidia.com/deploy/nvml-api/620/change-log.html
[Ref]: https://docs.nvidia.com/deploy/nvml-api/620/nvml-api-reference.html
[Init]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlInitializationAndCleanup.html
[Q]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html
[C]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceCommands.html
[FieldQuery]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlFieldValueQueries.html
[PowerFields]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlFieldValueEnums.html#c.NVML_FI_DEV_POWER_CURRENT_LIMIT
[Power]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html#_CPPv423nvmlDeviceGetPowerUsage12nvmlDevice_tPj
[Offset]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html#_CPPv425nvmlDeviceGetClockOffsets12nvmlDevice_tP17nvmlClockOffset_t
[Fan]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceCommands.html#_CPPv424nvmlDeviceSetFanSpeed_v212nvmlDevice_tjj
[RPM]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html#_CPPv424nvmlDeviceGetFanSpeedRPM12nvmlDevice_tP18nvmlFanSpeedInfo_t
[MemT]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlFieldValueEnums.html#c.NVML_FI_DEV_MEMORY_TEMP
[Therm]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html#_CPPv428nvmlDeviceGetThermalSettings12nvmlDevice_tjP24nvmlGpuThermalSettings_t
[Target]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceCommands.html#_CPPv433nvmlDeviceSetTemperatureThreshold12nvmlDevice_t27nvmlTemperatureThresholds_tPi
[Reasons]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlClocksEventReasons.html
[Util]: https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlDeviceQueries.html#_CPPv429nvmlDeviceGetUtilizationRates12nvmlDevice_tP17nvmlUtilization_t
[Release570]: https://www.nvidia.com/en-us/drivers/details/240524/
[Smi]: https://docs.nvidia.com/deploy/nvidia-smi/index.html
[X]: https://download.nvidia.com/XFree86/Linux-x86_64/590.48.01/README/xconfigoptions.html
[NC]: https://github.com/NVIDIA/nvidia-settings/blob/590.48.01/src/libXNVCtrl/NVCtrl.h
[MSI]: https://www.msi.com/blog/msi-gpu-safeguard-msi-afterburner-protect-your-gpu-by-reducing-power-during-abnormal-current
