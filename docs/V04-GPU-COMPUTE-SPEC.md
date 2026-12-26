# ISG 0.4 GPU 遥测、调参与计算任务协议

SDK 先调用 `gpu.inventory` 取得当前设备绑定。选择设备后，按 PCI 地址调用 `gpu.observations` 获取传感器数据，或用完整绑定读写参数、启动压力任务。独立压力任务只执行计算和校验，时钟与风扇由各自的控制接口管理。0.3 客户端继续使用原方法，默认录制仍使用 `RecordingLine` v1，并支持显式启用向后兼容的 `RecordingLine` v2 以记录多厂商 `gpu_observations` 与独立 `stress_status`。独立负载的可用性不会启用实体 GPU 的 OC 扫描。[公共类型](../crates/isg-protocol/src/v04/mod.rs) · [方法分发](../crates/isgd/src/ipc.rs) · [录制格式](../crates/isg-protocol/src/v03.rs)

## 公共套接字与设备绑定

默认 Unix 流套接字为 `/run/isg/isgd.sock`。每帧先写 4 字节大端无符号长度，再写对应长度的 UTF-8 JSON 正文。正文为 1 至 65,536 字节，长度不含前缀。每个请求含 `jsonrpc`（`"2.0"`）、正整数 `id`、`method` 和具名 `params` 对象。绑定、调参对象及数组中的控制点也用具名字段。成功响应以相同 `id` 返回 `result`，失败响应给出 `error.code` 和 `error.message`，能识别请求时回显 `id`。监控客户端可以发起读操作，写操作由服务端依据 Unix 对端凭证授权给 root 或 `isg-admin` 主组、附加组成员。[帧和响应](../crates/isg-protocol/src/rpc.rs) · [对端授权](../crates/isgd/src/os.rs)

下面两条请求分别获取模拟器设备清单和所选设备的详细采样。清单中每台设备都含已核验的 `binding`、`provider` 以及空的 `readings: []`。清单调用无需采样，选卡时不会把多张卡的完整传感器数组装入同一帧。`device` 省略或为 `null` 时枚举所有设备。没有设备时，全量查询可返回空数组。指定的地址已不存在时，服务端返回 `device_lost` 错误。

```json
{"jsonrpc":"2.0","id":1,"method":"gpu.inventory","params":{"require_sim":true}}
```

```json
{"jsonrpc":"2.0","id":2,"method":"gpu.observations","params":{"device":"0000:7e:00.0","require_sim":true}}
```

九种请求均接受 `require_sim` 布尔值，默认 `false`，表示接受当前守护进程的实际模式。传 `true` 时接收请求的守护进程必须处于模拟模式，客户端也应核对响应的 `simulated`。`GpuBinding` 含完整 PCI `bdf`、不透明的 `uuid`（可为 `null`）、非零 `generation`（`u64`）和 `vendor`（`nvidia` 或 `amd`）。从选中设备原样复制这四个字段。服务端按当前设备核对完整绑定。重启、驱动重新绑定或设备替换后重新枚举并确认目标。旧绑定与旧 `run_id` 不能转移到新设备或新守护进程。`id`、`generation`、`run_id`、计数与纳秒值使用 JSON 整数。JavaScript SDK 应使用能无损读写整数的 JSON 编解码器，超过 `2^53−1` 的值须保持整数精度并以 JSON 数字发送。测试向量含 `9007199254740993`。[绑定检查](../crates/isgd/src/gpu04.rs) · [线格式样例](../crates/isg-protocol/tests/fixtures/v04_wire.json)

## 方法

下表的参数列列出 `require_sim` 以外的字段。`binding` 均为 `GpuBinding`。

| 方法 | 权限 | 请求类型与字段 | 成功结果 |
| --- | --- | --- | --- |
| `gpu.inventory` | 读 | `GpuQuery`，`device`（可选 PCI BDF） | `GpuObservations`，所有 `readings` 数组为空 |
| `gpu.observations` | 读 | `GpuQuery`，`device`（可选 PCI BDF） | `GpuObservations` |
| `stress.start` | 写 | `StressPlan`，`binding`、`workload`、`expected_min_work`、`timeout_ms`、`seed` | `StressStatus`，含服务端分配的 `run_id` |
| `stress.status` | 读 | `StressLookup`，`binding`、`run_id` | `StressStatus` |
| `stress.cancel` | 写 | `StressLookup`，`binding`、`run_id` | `StressStatus`，保留已核验进度 |
| `vf.read` | 读 | `VfRead`，`binding`、`domain`（默认 `graphics`）、`table`（默认 `current`） | `VfResult` |
| `vf.write` | 写 | `VfWrite`，`binding`、`domain`、`points` | `VfResult`，同域 `current` 回读 |
| `amd.tuning.read` | 读 | `AmdTuningRead`，`binding` | `AmdTuningState` |
| `amd.tuning.write` | 写 | `AmdTuningWrite`，`binding`、完整 `tuning`、可选 `clamp`（默认 `false`） | `AmdTuningState`，含实际生效设置 |

`GpuObservations` 返回 `simulated` 和 `devices[]`。每个 `GpuObservation` 含 `binding`、`provider` 和 `readings[]`。每个 `Reading.key` 用 `provider`、`device_id`、`channel_id`、`metric` 和 `unit` 标识数据流，`device_id` 对应该卡的 BDF 或 UUID。采样同时给出 `bus_epoch`、`provider_epoch`、`sample_seq`、`value`、`collected_at_mono_ns`、`time_basis`、`status` 和 `ttl_ns`。按每个通道的状态、单位与单调时间判断有效性，`ok` 的零是有效值，缺测可为 `null`。同卡各通道可有不同状态。实体提供者 `nvml` 与 `amdgpu-sysfs` 独立采集，模拟提供者为 `sim.nvml` 与 `sim-amdgpu`。[采样字段与枚举](../crates/isg-protocol/src/telemetry.rs) · [枚举和采样](../crates/isgd/src/gpu04.rs)

NVIDIA 可在 `pcie` 通道同时发布原始和换算后的吞吐量。`transmit_native`、`receive_native` 保留来源的单位、数值、状态和采集时间。`transmit_gb_s`、`receive_gb_s` 的单位是十进制 `GB/s`。来源明确为 `B/s`、`kB/s` 或 `KiB/s` 时，相应换算系数为 `1/10^9`、`1000/10^9` 或 `1024/10^9`。当 NVML 仅标为 `KB/s` 且基数未核实时，保留这个原始标签，换算值标为不可用。独立压力任务的 `interconnect_gb_s` 通过实测往返字节和时间得出。[NVML 采样](../crates/isg-nvml-hal/src/sensors.rs)

物理设备的 `drm-sysfs` 来源报告该 PCI 设备下的连接器数量、连接状态和启用状态。读取前后均核验设备身份。驱动返回 `unknown` 时，数值为空。刷新周期、VRR 范围和桌面合成器的同步策略各自需要独立的数据来源。[DRM 采样](../crates/isgd/src/drm_display04.rs)

## 压力任务、终态与带宽

`StressPlan.workload` 接受 `vram` 或 `interconnect`。`expected_min_work` 为 1 至 `2^30` 个 `u32` 结果，`timeout_ms` 为 1 至 3,600,000 毫秒，二者均为 `u64`，`seed` 为 `u32`。同一 PCI 地址同时由一个压力工作进程持有，确认回收后才可再用。启动或取消返回的是当前快照。客户端断开后守护进程继续监督任务，可通过原绑定及非零 `run_id` 重新查询。`termination_reason` 为 `null` 时任务尚未取得终态。首个终态固定，迟到的事件不会覆盖结果，其他任务或替换卡的事件不会计入本次任务。[任务状态机](../crates/isgd/src/stress04.rs)

`StressStatus` 含 `run_id`、`binding`、`simulated`、`workload`、`expected_min_work`、`completed_work`、`data_errors`、`termination_reason`、`passed`、`backend`、`measurement`、`vram_gib_s` 和 `interconnect_gb_s`。一次工作量是一个完成比对的 32 位结果。Vulkan 路径等待栅栏、回读，然后用种子和索引独立计算 CPU 参考值逐字比较。比对过的字计入 `completed_work`，其中不一致的字计入 `data_errors`。取消或失败保留已有计数。CPU 参考计算只做校验，本协议没有 CPU 基准测试。[计算着色器](../crates/isg-compute-worker/shaders/stress.comp) · [独立参考实现](../crates/isg-compute-worker/src/reference.rs)

`passed` 是响应中必有的布尔值。守护进程以启动时保留的门槛核验回报，收到有效完成回报并确认工作进程成功退出后才发布 `completed`。SDK 可按下式校验响应。

```text
passed = termination_reason == "completed" && expected_min_work > 0
         && completed_work >= expected_min_work && data_errors == 0
```

终态包括 `completed`（完成）、`cancelled`（取消）、`timed_out`（超时）、`gpu_hang`（GPU 挂起）、`device_lost`（设备失联）、`driver_reset`（驱动重置）、`out_of_memory`（内存不足）、`data_mismatch`（数据不符）、`worker_exit`（进程异常结束）、`protocol_error`（协议错误）、`unsupported`（缺少能力）、`insufficient_work`（比对量不足）。设备失联、重置、挂起和内存不足须各有对应证据。超期按 `timed_out` 记录，仅有进程退出或 SIGKILL 不能证明硬件故障。[状态验证](../crates/isg-protocol/src/v04/validation.rs) · [Vulkan 错误分类](../crates/isg-compute-worker/src/fence.rs)

`measurement` 可为 `null`，有效时含 `bytes`、`elapsed_ns`（均为 `u64`）和 `time_basis`。两种负载统一按 **每个已比对的字 8 B** 计，即 `bytes = 8 × completed_work`。速率由已计字节及对应批次的实际耗时计算。

| 负载 | 计入的 8 B 和时间依据 | 有效速率 |
| --- | --- | --- |
| `vram` | 着色器读 4 B、写 4 B。`device_timestamp` 为包围计算派发的设备时间戳区间 | `vram_gib_s = bytes / (elapsed_ns / 10^9) / 2^30`，单位 GiB/s |
| `interconnect` | 上传 4 B、下载 4 B。`host_round_trip` 为主机提交至栅栏完成、回读内存可见的往返区间，包含该次派发开销 | `interconnect_gb_s = bytes / (elapsed_ns / 10^9) / 10^9`，单位 GB/s |

另一负载的速率字段为 `null`。缺少匹配的时间依据、经过时间为零或得不到有限速率时也返回 `null`。`backend` 可在准备期间为 `null`。`simulator` 运行合成负载，`simulated=true` ，带宽为 `null`。`vulkan_hardware` 要求独立识别到指定实体卡。`vulkan_software` 属于显式 `--self-check-vulkan-software` 软件 ICD 自检路径，`simulated=false` 也须按 `backend` 区分来源。模拟器和软件 ICD 的通过结果仅适用于各自后端，实体卡验收需要目标硬件上的独立记录。[Vulkan 提交、计时与回读](../crates/isg-compute-worker/src/vulkan.rs) · [设备选择](../crates/isg-compute-worker/src/device.rs) · [工作进程入口](../crates/isg-compute-worker/src/main.rs)

## NVIDIA 与 AMD 控制

**NVIDIA** 的 `domain` 可编码 `graphics`、`memory`、`crossbar`、`system`、`video`。当前模拟器支持 `graphics`。`table` 可为 `base` 或 `current`。`VfResult` 含 `binding`、`simulated`、`domain`、`table`、`curve`、`sampled_at_ns`、`cache_age_ms`、`cached`、`source`。`curve` 含 `points` 和 `lock`，点坐标为 `mv`、`base_mhz`、`offset_mhz`。`vf.write` 提交 1 至 256 个具名 `{index, offset_mhz}` 调整，`index` 为不重复的零基索引 0 至 255，`offset_mhz` 为该点相对基频的有符号绝对偏移（`i32`）。同时检查实际表长和设备偏移限值。[调参类型](../crates/isg-protocol/src/v04/tuning.rs) · [曲线验证](../crates/isg-nvml-hal/src/vf_validation.rs)

`current` 按卡、完整身份和时钟域隔离缓存，绑定或曲线版本改变即失效。默认有效期 2,000 ms，可用 `--vf-cache-ms` 设置，设零始终重新采集。`base` 总是重新读取。读取和变更串行，相关标量、锁定及扫描写入会使相应卡的缓存失效。成功写入须绕过缓存，在同卡同域重新读取 `current`，核对全部节点和锁。实体 NVML 逐点精确读取、写入均报告 `unsupported`，既有标量近似预览仍走原接口。[缓存规则](../crates/isg-nvml-hal/src/vf_cache.rs) · [模拟器回读](../crates/isg-sim/src/scan_device.rs) · [实体后端接口](../crates/isg-nvml-hal/src/lib.rs)

**AMD** 的 `AmdTuningState` 含 `binding`、`simulated`、`capabilities`、`tuning`。实体 `amdgpu` 的只读路径解析目标设备明确标注单位的频率上下限、电压偏移和风扇锚点。当前设置齐全且风扇恰有五点时，`amd.tuning.read` 可返回完整状态。单项观测保留各自的可用性。[物理读回](../crates/isg-amdgpu/src/overdrive.rs)

模拟设备支持写入完整的 `core_min_mhz`、`core_max_mhz`（均为 `u32`，最小值须小于或等于最大值）、`voltage_offset_mv`（有符号 `i32`），以及 **恰好五个** 按提交顺序排列的 `{temperature_c, duty_percent}` 风扇锚点。温度为整数摄氏度，必须严格递增。生效占空比为 0 至 100 的整数百分比，允许持平且不得下降。实体写入返回 `unsupported`。

`capabilities` 为最低和最高核心频率、电压偏移及 `fan_temperature_c`、`fan_duty_percent` 分别报告范围。每项 `min`、`max` 含端点。缺失所需范围（`null`）会得到 `unsupported`。`step`、`step_origin` 均缺省时只校验范围。两者均有值时要求正步长且 `(value - step_origin) mod step == 0`。倒置范围、零步长、字段仅有一项或范围内没有合法步进值的能力声明会产生 `readback` 错误。服务端先验证整组候选，再一次性应用。[AMD 范围与步长](../crates/isg-amdgpu/src/controls.rs) · [模拟器读写](../crates/isg-amdgpu/src/simulation.rs)

省略 `clamp` 或传 `false` 时，任一值越界或不在设备声明的步长上，整组请求都会被拒绝。模拟器收到显式 `"clamp":true` 后，在设备闭区间与字段取值域的交集中选取最近的合法值。例如，在设备声明偏移范围为 −100 至 0 mV、步长 10 mV、起点 0 mV 时，请求 −25 mV 将生效为 −30 mV，等距时取数值较小者。风扇占空比还受到 0 至 100% 的限制。请求和钳位后的整组设置都须符合原有顺序。核心时钟上下限交叉、两个温度锚点重合、声明不完整或交集无合法点时整组拒绝。客户端从返回的 `AmdTuningState.tuning` 读取实际生效值。

## 私有工作进程

每个工作进程仅运行一个任务。模拟器通过继承的标准输入输出管道直接接收 `start`。实体路径由 systemd 在 `/run/isg-compute/worker.sock`（root、`0600`）接受一个 Unix 流连接，专用非特权用户运行工作进程。每条私有消息是一个带 `type` 标签的 UTF-8 JSON 对象，以 LF 结尾，**含 LF 共至多 65,536 字节**。截断、无效 UTF-8、重复键、未知字段和顶层位置数组都会被拒绝。公开 RPC 不接受工作进程路径、命令行或后端选择。[私有帧定义](../crates/isg-protocol/src/v04/worker.rs) · [套接字单元](../packaging/systemd/isg-compute.socket)

实体握手依次为工作进程发 `{"type":"hello"}`、守护进程核对内核凭证和 systemd 实例并回同一条 `hello`、工作进程再发 `hello`。守护进程确认第二次问候来自同一进程后才发 `start`。工作进程在派发前核对 Vulkan 厂商、PCI/DRM 对应的 BDF，以及绑定中提供的 UUID。匹配必须唯一。[守护进程握手](../crates/isgd/src/stress_physical04.rs) · [工作进程握手](../crates/isg-compute-worker/src/transport.rs)

| 方向 | `type` | 除 `type` 外的字段 |
| --- | --- | --- |
| 守护进程 → 工作进程 | `start` | `run_id`、完整 `plan`（`StressPlan`） |
| 守护进程 → 工作进程 | `cancel` | `run_id`、`binding` |
| 工作进程 → 守护进程 | `ready` | `run_id`、`binding`、`backend` |
| 工作进程 → 守护进程 | `progress` | `run_id`、`binding`、累计 `completed_work`、累计 `data_errors` |
| 工作进程 → 守护进程 | `final` | `run_id`、`binding`、`completed_work`、`data_errors`、`reason`、`measurement`（可为 `null`） |

初始化失败可在 `ready` 之前直接返回零计数的失败 `final`。守护进程核对事件身份、顺序和累计计数，并自行派生公共 `passed`。取消、超时或异常终止后由守护进程确认进程或对应单元已回收，再释放设备。[计算任务监督](../crates/isgd/src/stress_transport04.rs)

## 向后兼容的 v2 录制与离线回放

- **协商与默认兼容性**：`RecordStartParams` 新增可选 `version` 字段（默认 `1`，`v1` 在线缆上省略 `"version"`，与 v0.3／v0.4 守护进程和客户端逐字节兼容；显式传入 `2` 时旧版守护进程因拒绝未知字段返回 `-32602`）。`RecordStatus` 新增可选 `version` 字段（空闲或 v1 时省略，v2 时返回 `2`）。非法版本号返回 `-32602`。
- **v2 行类型**：`RecordingLine` 保持 `{version, at_mono_ns, kind, ...}` 封装并新增两种 `RecordingEvent`：
  - `kind: "gpu_observations"`（字段 `observations: GpuObservations`）：保留多厂商提供者（`nvml`、`amdgpu-sysfs`、`drm-sysfs`、`sim.nvml`、`sim-amdgpu`）、单位、7 类状态、单调时间、TTL 及 `0.0` 与 `null` 的语义区分。
  - `kind: "stress_status"`（字段 `status: StressStatus`）：保留完整 64 位 `run_id`／`generation`、进度、终态原因、派生 `passed` 及严格的 `vram_gib_s`（GiB/s）与 `interconnect_gb_s`（GB/s）分离。
- **不变量与时钟域**：v1 行严禁包含 v2 事件，单份 JSONL 严禁混用 v1 与 v2 行；v1 会话收到 v2 事件时静默忽略且 `dropped == 0`。守护进程所有 v2 录制行均由 `ipc::worker` 在单一单调时钟域统一打标并写入（不在后台监督线程直接写盘），环形缓冲轮转生成匹配版本的 `gap` 标记，`record-stop` 提交前先刷新剩余压测状态快照。
- **离线回放投影**：`Replay` 暴露 `version()`、`observations_at(position_ns)`（返回 `RecordedObservations { captured_at_mono_ns, observations }`，遇 `gap` 失效直至下一条观测）与 `stress_runs_at(position_ns)`（返回 `Vec<ReplayedStressRun { at_mono_ns, position_ns, status, gap_after }>`，非终态后遇 `gap` 置 `gap_after: true`，终态跨后续 `gap` 保留）。[录制与回放实现](../crates/isg-telemetry-bus/src/replay.rs) · [CLI 录制用法](V04-CLI.md#v2-录制与离线回放)

## 模拟 AMD 故障与场景注入（仅 `--sim`）

在模拟守护进程（`isgd --sim`）下，既有写权限方法 `sim-inject` 对模拟 AMD 设备 `0000:7e:00.0` 额外支持 `SimFault::AmdScenario`（`overdrive_clamp`、`read_unsupported`、`write_unsupported`、`device_loss`、`generation_change`、`reset`）、`SimFault::AmdTuningFault { read, write }`、`SimFault::AmdTuningCaps { capabilities }`，以及既有通用故障 `lose_device`、`reconnect`、`replace_device`、`temperature`、`stale` 与 `clear_faults`；在 NVML 模拟器离线时仍可独立注入，并在失联／换代后即时复核活动压测绑定。实体守护进程与 NVML 设备对 AMD 专属故障一律返回 `-32004`（`unsupported`），非管理员会话返回 `-32003`，实体 `amdgpu-sysfs` 读取路径保持严格只读。[故障定义](../crates/isg-protocol/src/engine.rs) · [模拟分发](../crates/isgd/src/sim_amd04.rs)
