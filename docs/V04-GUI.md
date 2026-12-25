# v0.4 桌面的 GPU 观测与独立压力测试

在普通用户的 Linux 桌面启动 `isg-gui`，从左侧导航或窄窗口的 **View** 选择 **GPU stress**。这一页单独选卡，只读取观测数据和运行压力任务。**Dashboard** 的设置试用、**V/F curve** 的曲线草稿和 **OC Scanner** 的扫描任务各自在原页面操作。

## 连接并选卡

`isg-gui` 默认连接 `/run/isg/isgd.sock`，并拒绝以 `root`、setuid 或 setgid 启动；若要在桌面以 **Administrator** 会话启停压力测试（包括模拟模式），请使用已加入 `isg-admin` 并重新登录的普通用户会话。演练时，先启动隔离的 `isgd --sim`。在创建模拟服务的同一终端运行 `isg-gui --socket "$run/control.sock"`，等顶部显示 **Connected**，核对选卡旁为 **Simulated GPU**。只观察时可运行 `isg-gui --readonly --socket "$run/control.sock"`。实体服务在同一位置显示 **Hardware GPU**。[隔离模拟器启动步骤](USER-GUIDE.md#启动隔离模拟器) · [CLI 与模拟前置条件](V04-CLI.md)

在 **GPU** 下拉框核对厂商和完整 PCI BDF，再核对下方的 **Generation** 和 **UUID**。守护进程将厂商、BDF、代次和可选 UUID 一起绑定到任务，界面还校验模拟模式。AMD 卡可显示 **UUID unavailable**，交接任务时将 UUID 记为缺失。换卡或服务重启后重新核对整组身份，同一 BDF 可以对应新的代次。空清单显示 **The daemon reported no GPUs.**

## 读取观测数据

选卡时，桌面用只读 RPC `gpu.inventory` 获取每张卡的绑定和提供者。**GPU observations** 再通过 `gpu.observations` 按选定 BDF 读取传感器，并核验完整绑定。先看 **Synthetic readings** 或 **Hardware readings** 及其提供者，再按通道和指标查看数值、单位、来源和状态。`0 W` 是实际报告的零值。`No value (W)` 表示这个来源没有数值，可根据 **Unavailable**、**Unsupported**、**Timeout** 或 **Permission denied** 等状态查找原因。

**Direct read** 与 **Provider acquisition time** 分别表示直接读取和提供者采集。`Collected` 为单调时钟纳秒，`Age ≥` 为可确认的年龄下限，`TTL` 为有效期。到期会标记 **Stale**。`Last reported` 保留上次报告值。缺少时间依据时显示 **Age unknown**。

## 启动、跟踪与取消

1. 在 **Administrator** 会话的 **Standalone stress** 区，从 **Workload** 选择 **VRAM** 或 **Interconnect**。在 **Minimum verified u32 values** 填要比较的 32 位结果个数，在 **Timeout (ms)** 填毫秒数，**Seed** 决定测试数据。点击 **Start stress** 发送 `stress.start`。**Start pending** 表示等待回执。收到任务状态后，记下 `Run` 行的完整十进制编号、BDF 和负载。
2. 已有编号时，在同一绑定的 **Run ID** 填守护进程签发的非零 `u64`，点击 **Monitor run**。**Read-only session** 也可这样跟踪。请按十进制原文传递，保留全部数字，例如界面测试中的 `18446744073709551615`。**Looking up run** 表示正在查询。进入 **Running** 后，本页自动轮询只读的 `stress.status`。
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

用 `isg-gui --replay session.jsonl` 直接打开本地 v1 录制，只显示 **Replay**，无需连接守护进程。也可在该页的 **Recording file** 输入路径并点击 **Open**。文件须为常规 JSONL，最大 64 MiB，每行最多 1 MiB，总计最多 131,072 行。用 **Position** 选择时刻，在 **Readings at cursor** 查看当时的遥测。录制可含遥测帧、保护事件、原有扫描事件及缺口。`gap` 后须等到下一帧才恢复读数。页上的 **Version 1 recording · standalone stress results unavailable** 表示这种格式没有独立压力任务的编号、计数、带宽或结论。
