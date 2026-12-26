# v0.4 桌面的 GPU 观测、调参、验机与独立压力测试

在普通用户的 Linux 桌面启动 `isg-gui`，从左侧导航或窄窗口的 **View** 可进入 **GPU stress**（独立观测与压测）、**V/F curve**（含 **Scalar planner (v0.3)** 与 **Exact V/F table (v0.4)** 模式切换）、**AMD tuning**（标题 **AMD OverDrive tuning**）、**Acceptance**（标题 **GPU acceptance**）、**Simulator**（含 **Simulator scenarios** 与 **AMD simulator (0000:7e:00.0)**）与 **Replay**（在线 **Live recording** 与 **Offline replay**）。各 v0.4 页面使用独立的状态通道与设备选择，互不干扰正在进行的压测查询，也不改变 **Dashboard** 的设置试用或 **OC Scanner** 的既有操作；**GPU stress**、**AMD tuning**、**Acceptance** 以及 **V/F curve → Exact V/F table (v0.4)** 均刻意屏蔽旧版全局快捷键（`Ctrl+Enter`、`Ctrl+R`），防止误提交写操作或误触发旧版 NVML 复位。侧边栏未保存草稿红点覆盖 **Dashboard**、**AMD tuning**、**V/F curve**（含标量与精确模式暂存）、**Fans** 与 **Profiles**（纯 AMD 主机同样生效）。

## 连接并选卡

`isg-gui` 默认连接 `/run/isg/isgd.sock`，并拒绝以 `root`、setuid 或 setgid 启动；若要在桌面以 **Administrator** 会话启停压力测试（包括模拟模式），请使用已加入 `isg-admin` 并重新登录的普通用户会话。演练时，先启动隔离的 `isgd --sim`。在创建模拟服务的同一终端运行 `isg-gui --socket "$run/control.sock"`，等顶部显示 **Connected**，核对选卡旁为 **Simulated GPU**。只观察时可运行 `isg-gui --readonly --socket "$run/control.sock"`。实体服务在同一位置显示 **Hardware GPU**。[隔离模拟器启动步骤](USER-GUIDE.md#启动隔离模拟器) · [CLI 与模拟前置条件](V04-CLI.md)

在 **GPU** 下拉框核对厂商和完整 PCI BDF，再核对下方的 **Generation** 和 **UUID**。守护进程将厂商、BDF、代次和可选 UUID 一起绑定到任务，界面还校验模拟模式。AMD 卡可显示 **UUID unavailable**，交接任务时将 UUID 记为缺失。换卡或服务重启后重新核对整组身份，同一 BDF 可以对应新的代次。空清单显示 **The daemon reported no GPUs.**

## 读取观测数据

选卡时，桌面用只读 RPC `gpu.inventory` 获取每张卡的绑定和提供者。**GPU observations** 再通过 `gpu.observations` 按选定 BDF 读取传感器，并核验完整绑定。先看 **Synthetic readings** 或 **Hardware readings** 及其提供者，再按通道和指标查看数值、单位、来源和状态。`0 W` 是实际报告的零值。`No value (W)` 表示这个来源没有数值，可根据 **Unavailable**、**Unsupported**、**Timeout** 或 **Permission denied** 等状态查找原因。

**Direct read** 与 **Provider acquisition time** 分别表示直接读取和提供者采集。`Collected` 为单调时钟纳秒，`Age ≥` 为可确认的年龄下限，`TTL` 为有效期。到期会标记 **Stale**。`Last reported` 保留上次报告值。缺少时间依据时显示 **Age unknown**。**GPU observations** 上方提供紧凑筛选栏，可按 **Status**（`All` / `OK` / `Unavailable & Unsupported`）与 **Group**（`All` / `Thermal` / `Clocks` / `Power` / `Memory` / `PCIe & ECC` / `Fans` / `Display` / `OverDrive`）筛选，并在启用筛选时提供 **Clear filters**（默认均为 `All` / `All`）；全部 9 项 `clock_reason_*` 指标在 **Telemetry** 图表组件中归类至 **Throttling** 分组，在 **GPU observations** 筛选栏中归属 **Clocks** 分组。

## 启动、跟踪与取消

1. 在 **Administrator** 会话的 **Standalone stress** 区，从 **Workload** 选择 **VRAM** 或 **Interconnect**。在 **Minimum verified u32 values** 填要比较的 32 位结果个数，在 **Timeout (ms)** 填毫秒数，**Seed** 决定测试数据。点击 **Start stress** 发送 `stress.start`。**Start pending** 表示等待回执。收到任务状态后，可通过 `Run` 行旁的 **Copy Run ID** 按钮复制完整十进制 `u64` 编号，并核对 BDF 和负载。
2. 已有编号时，在同一绑定的 **Run ID** 填守护进程签发的非零 `u64`，按回车键或点击 **Monitor run** 立即查询。**Read-only session** 也可这样跟踪。请按十进制原文传递，保留全部数字，例如界面测试中的 `18446744073709551615`。**Looking up run** 表示正在查询。进入 **Running** 后，本页自动轮询只读的 `stress.status`。
3. 需要停止时，管理员点击 **Cancel run** 发送 `stress.cancel`。**Cancellation requested · awaiting terminal status** 表示仍在等终态。任务可能已先完成，继续等待 **Final status** 并读取原因。若断线时显示 **Start outcome unconfirmed**，守护进程可能已启动任务。断线期间显示最后一次已知状态，取得原编号后用 **Monitor run** 核对。

桌面在排队或写前身份复核期间超时时，会说明请求尚未发出。此时可重新点击启动或取消。开始传输后断线时会保留不确定状态。已收到的编号、比较数和终态仍可在断线页面核对。

## 判读结果

**Verified u32 values** 显示「已逐一比较的结果数 / 请求的最低数」。Vulkan 负载在 GPU 完成并回读后，将每个 `u32` 与独立计算的 CPU 参考值比较。**Data errors** 统计其中不匹配的个数。只有首个获确认的终态才显示结论。**Completed · Passed** 要求原因是 `completed`、最低数大于零、比较数达到最低数，且错误数为零。取消或超时时会保留已比较的数量，分别显示 **Cancelled · Did not pass** 或 **Timed out · Did not pass**。即使原因是 **Completed**，`0 / 64` 且零错误也显示 **Completed · Did not pass**。

| 显示项 | 字节数和计时依据 |
|---|---|
| **VRAM bandwidth (GiB/s)** | 每个结果计 4 字节读和 4 字节写。用 `device timestamps` 的设备时间差换算，每 GiB 为 2³⁰ 字节。 |
| **Interconnect bandwidth (GB/s)** | 每个结果计 4 字节上传和 4 字节下载。用 `host round trip` 的主机往返时间换算，每 GB 为 10⁹ 字节。 |

有计量数据时，**Measurement** 显示字节数、经过的纳秒数及计时依据。缺少有效速率时显示 **Unavailable**。**Execution backend** 区分 **Simulator**、**Vulkan hardware**、**Software Vulkan**，缺少后端信息时显示 **Unreported**。本地界面测试用构造的回执核对显示、换卡和取消行为。实体卡的带宽与稳定性需要在对应硬件上测量。[界面测试样例](../crates/isg-gui/src/views/gpu_stress/goldens.rs)

## 离线回放

用 `isg-gui --replay session.jsonl` 直接打开本地录制，只显示 **Replay**（隐藏实时控制、**Live recording**、**AMD tuning**、**Acceptance** 等需连接守护进程的视图），无需连接守护进程。也可在该页的 **Offline replay** 区输入 **Recording file** 路径并点击 **Open**，或直接拖入文件。文件须为常规 JSONL，最大 64 MiB，每行最多 1 MiB，总计最多 131,072 行，且严禁在同一文件内混用 v1 与 v2 行。用 **Position** 选择时刻，在 **Readings at cursor** 查看当时的遥测。录制可含遥测帧、保护事件、原有扫描事件及缺口；当时间线包含缺口时，可使用 **Previous gap** 与 **Next gap** 快速跳转，`gap` 后须等到下一帧或下一条观测才恢复读数。

- **v1 录制**：页上保留 **Version 1 recording · standalone stress results unavailable** 提示，保持原有布局，表明该格式不含独立压力任务的编号、计数、带宽或结论。
- **v2 录制（由 `isgctl record start --format v2` 或在线 **Live recording** 生成）**：页上显示 **Version 2 recording · GPU observations and standalone stress included**，时间轴底部叠加压测事件标记并提供 **Previous stress event**／**Next stress event** 跳转，**Events** 列表中的压测记录支持点击跳转至对应时刻。游标下额外展示两节只读视图：
  - **Standalone stress runs at cursor**：按运行编号展示完整 64 位 `Run` 编号、进度条、**Verified u32 values**、**Data errors**、分列显示的 **VRAM bandwidth (GiB/s)** 或 **Interconnect bandwidth (GB/s)**、**Execution backend**、**Measurement** 以及终态判定（例如 **Completed · Passed**、**Cancelled · Did not pass**）。非终态任务之后若出现录制缺口，页面会提示后续进度或终态可能缺失；已确认的终态在后续缺口后保持显示。
  - **GPU observations at cursor**：按设备展示厂商、BDF、代次、UUID 与提供者，保留 `0` 值与 **No value**（**Unavailable**／**Unsupported** 等 7 类状态）的区分，按游标时刻重算 TTL 标记 **Stale**，并在遇到 `gap` 后保持不可用直至下一条观测。

### 在线实时录制（Live recording）

在连接在线守护进程时（非 `--replay` 离线模式且已连接），**Replay** 顶部会显示 **Live recording** 区（不依赖已选中的 NVML 卡，纯 AMD 主机或无 `isg-sim` 模拟会话同样可用，且启停录制不会清除现有 NVML 看门狗状态）：

- **格式与边界**：在 **v2 (GPU observations + stress)**（默认，线缆发送 `"version": 2`）与 **v1 (legacy)**（线缆省略 `"version"`）之间切换，设置 **Max duration**（`1..=86400 s`）、**Max size**（`1024..=67108864 B`）以及可选的 **Save to (optional)** 保存路径（限制 `<= 4096` 字节，拒绝 `..`、符号链接与目录）。
- **启停与回放联动**：具备写权限的管理员会话可点击 **Start recording**／**Stop recording**（监控与 `--readonly` 会话禁用写按钮但可查询与下载），点击 **Refresh status** 查看实时计数（`id`、`Idle`/`Active`/`Stopped`、`v1`/`v2`、`bytes`、`dropped`）；停止后点击 **Download & open in Replay** 在后台线程按页拉取（受单页与总字节上限约束）、原子写入并校验格式后直接在下方 **Offline replay** 中打开，不阻塞界面渲染。

## AMD OverDrive 调参（AMD tuning）

在侧边栏打开 **AMD tuning**（页面标题 **AMD OverDrive tuning**），桌面通过独立通道调用只读 `gpu.inventory` 枚举 AMD 设备绑定（不从 v0.3 `DeviceCaps` 拼接），再用 `amd.tuning.read` 读取核心频率上下限、有符号电压偏移（mV）、5 锚点风扇曲线图／表及 **Declared OverDrive capabilities**（含范围、步长与起点或 `Range unreported`）；页面提供 **Copy JSON** 按钮复制当前格式化 `AmdTuningState` JSON。

- **实体 AMD GPU**：页面强制保持只读，不提供任何调参编辑或应用控件，并明确提示物理 OverDrive 写入由守护进程拒绝。管理员会话可使用 **Verify physical write refusal** 按钮发送一条无破坏性的 `amd.tuning.write` 探测请求，核实守护进程返回 `-32004` 且随后的 `amd.tuning.read` 读回未发生变化；监控会话或 `--readonly` 在本地客户端传输前即拦截写入。
- **模拟 AMD GPU（`sim-amdgpu`）**：管理员会话可编辑核心频率上下限、有符号电压偏移及 5 组 `(°C, %)` 风扇锚点（有未提交修改时侧边栏 **AMD tuning** 亮起草稿红点），对比 **Apply (strict reject)**（`clamp: false`，越界或未对齐步长时整组拒绝并保留已应用状态）与 **Apply with clamp**（`clamp: true`，钳位生效后逐项展示请求值与实际生效值的差异）。

## 精确 V/F 表（V/F curve → Exact V/F table (v0.4)）

**V/F curve** 顶部保留默认选中的 **Scalar planner (v0.3)**（原有 256 点草稿、拖拽、预测线、`Ctrl+F`／`Ctrl+R` 与试用看门狗流程 100% 不变），同时提供切换至 **Exact V/F table (v0.4)** 的双模式栏（进入精确模式后自动屏蔽旧版 `Ctrl+R`／`Ctrl+Enter` 快捷键，防止误触发标量复位）。

- 切换后页面通过独立通道的 `gpu.inventory` 选中 NVIDIA GPU，支持选择时钟域（`Graphics`、`Memory`、`Crossbar`、`System`、`Video`）并显式点击 **Read Current**、**Read Base** 或 **Read Base & Current** 调用 `vf.read`（不自动后台高频轮询，便于观察缓存命中），可点击 **Copy JSON** 复制格式化 `VfResult` JSON。
- **Provenance** 区展示 `Source`、`Cache state`（`Cached` 或 `Fresh (uncached)`）、`Cache age`（ms）、`Sampled at`（ns）与 `Mode / Lock`，下方叠加 **Base curve**／**Current curve** 曲线图与分页 256 点明细表。
- **实体 NVIDIA GPU**：明确提示物理 NVIDIA 精确 V/F 表不受支持（`-32004`，读写均不可用），不显示稀疏写入控件。
- **模拟 NVIDIA GPU**：管理员会话可通过 **Stage point**、**Reset all to Base (0 MHz)** 与 **Clear staged** 暂存 1 至 256 个稀疏点偏移（存在暂存点时侧边栏 **V/F curve** 亮起红点），点击 **Apply sparse write (vf.write)** 提交并核验未缓存回读（`cached == false`）；切换卡、时钟域或连接代次变化会自动清空暂存点。

## 多厂商与只读验机（Acceptance）

在侧边栏打开 **Acceptance**（页面标题 **GPU acceptance**），支持在线经 `isgd` RPC 驱动验机及离线查阅 `AcceptanceReport` JSON。在线模式**绝不自动启动**，仅在点击 **Run acceptance** 后按所选工作流执行，并可随时点击 **Cancel** 中止（运行 AMD 压测步骤时会发送 `stress.cancel`）：

- **Read-only (v04_readonly)**：NVIDIA 5 步只读流程或 AMD 5 步只读流程（零硬件写入，监控与 `--readonly` 会话均可执行）。
- **AMD v0.4 (amd_v04)**：7 步完整流程，覆盖只读遥测、OverDrive 回读、物理写拒绝与独立 `vram`／`interconnect` 压测（可调 `Stress work (u32)` 与 `Stress timeout (ms)`）。
- **NVIDIA 6-step**：原有 6 步可逆试用、看门狗回滚与外部风扇所有权验证（可调 `Reversible trial (s)`）。

下方 **Acceptance report summary & JSON** 区在离线或在线状态下均可使用：支持输入路径点击 **Load JSON**（或拖放最大 1 MiB 的常规 JSON 文件）、展开 **Import pasted JSON** 后点击 **Parse JSON** 导入 `isgctl --json accept` 报告，以分色步骤表呈现 `Passed`／`Failed`／`Unsupported`／`Skipped` 及原因码；除 **Copy JSON** 外，亦支持原子 **Export JSON**（校验路径 `<= 4096` 字节，拒绝 `..`、符号链接与目录，经临时文件加 `rename` 写入脱敏 `AcceptanceReport` JSON）。

## 模拟面板（Simulator）

连接到 `isgd --sim` 时，侧边栏 **Simulator** 页同时提供 **Simulator scenarios**（原有 6 项 NVML 预设场景）与 **AMD simulator (0000:7e:00.0)**（即使未选中 NVML 卡或运行纯 AMD 模拟会话也独立显示）：

- **一键 AMD 场景预设**：**OverDrive clamp**、**Read unsupported**、**Write unsupported**、**Device loss**、**Generation change**、**Reset**。
- **Quick faults**：快速注入 **Temperature**（`-100..=250 °C`）、**Stale**（`GPU temperature` / `GPU utilization` / `All metrics`）以及 **Clear faults**，全部经 `sim-inject` 投递至 `0000:7e:00.0` 并严格受模拟模式与管理员写权限保护（非管理员或 `--readonly` 仅显示只读提示）。
