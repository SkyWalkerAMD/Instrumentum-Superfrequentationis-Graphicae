# ISG 命令行与桌面使用手册

安装包、服务启动和 `isg-admin` 授权步骤见[安装说明](../README.md#安装与升级)。本手册的写入演示均使用独立的模拟套接字。实体卡先记录驱动、BDF、UUID 和可恢复的设置回读，再按[硬件验收步骤](HARDWARE-ACCEPTANCE.md)操作。

## 连接与选卡

`isgctl` 和 `isg-gui` 默认连接 `/run/isg/isgd.sock`，均可用 `--socket PATH` 改选本地服务。执行下列命令可以核对本次连接的身份，列出设备，并持续观察当前会话。

```sh
isgctl --json whoami
isgctl --json probe-caps
isgctl watch --live
```

`whoami` 的 `effective_role` 为 `monitor` 或 `administrator`，`can_write` 反映此连接的内核权限，`sim_mode` 反映服务选用的后端。GUI 还可用 `--readonly` 主动收窄权限。完整 PCI BDF 形如 `0000:21:00.0`。多卡操作应从枚举中选取目标 BDF，再核对 UUID。桌面进程在普通用户的 X11 或 Wayland 会话中启动。

## 启动隔离模拟器

在装有核心包的 Linux 主机上开启一个 Bash 终端。以下命令创建两个独立进程，分别保存虚拟设备状态和控制事务。已有系统服务可以继续使用自己的套接字。只读演示可使用现有普通账户。若要试用曲线、触发模拟场景或确认告警，使用已经重新登录的 `isg-admin` 组账户。

```bash
run=$(mktemp -d "${XDG_RUNTIME_DIR:-/tmp}/isg-demo.XXXXXXXX")
wait_socket() {
    for _ in {1..100}; do
        [ -S "$1" ] && return 0
        kill -0 "$2" 2>/dev/null || break
        sleep 0.1
    done
    cat "$3" >&2
    return 1
}
start_demo() {
    isg-sim serve --socket "$run/device.sock" --state-dir "$run/hardware" --driver 570 >"$run/sim.log" 2>&1 &
    sim_pid=$!
    wait_socket "$run/device.sock" "$sim_pid" "$run/sim.log" || return 1
    /usr/sbin/isgd --sim --sim-socket "$run/device.sock" --socket "$run/control.sock" \
        --state-dir "$run/control" >"$run/daemon.log" 2>&1 &
    daemon_pid=$!
    wait_socket "$run/control.sock" "$daemon_pid" "$run/daemon.log"
}
stop_demo() {
    if [ -n "${daemon_pid:-}" ]; then kill "$daemon_pid" 2>/dev/null || :; wait "$daemon_pid" || :; daemon_pid=; fi
    if [ -n "${sim_pid:-}" ]; then kill "$sim_pid" 2>/dev/null || :; wait "$sim_pid" || :; sim_pid=; fi
}
democtl() { isgctl --socket "${run:?}/control.sock" "$@"; }

start_demo && democtl --json whoami
democtl --json probe-caps | tee "$run/caps.json"
gpu=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["devices"][0]["identity"]["bdf"])' "$run/caps.json")
printf '模拟 GPU %s，数据目录 %s\n' "$gpu" "$run"
```

继续在同一终端使用 `democtl`、`$gpu` 和 `$run`。写入前检查 `whoami` 同时显示 `sim_mode: true` 和 `can_write: true`。安装桌面包的用户可以从此终端打开同一个模拟服务，在窗口中操作或边看边运行下面的 CLI 示例。

```sh
isg-gui --socket "$run/control.sock" --theme dark &
```

### 监控、单位与输出

```sh
democtl status --device "$gpu"
democtl watch --device "$gpu" --live --interval-ms 500 --count 10
democtl --json watch --device "$gpu" --count 3 > "$run/telemetry.jsonl"
```

`watch --live` 在终端显示实时界面，使用 `q`、Esc 或 Ctrl+C 退出。输出到文件或管道时沿用原有文本，`--json` 始终逐帧输出 JSON。机器采集可按完整流键区分同一 GPU 下的风扇、温度测点和不同提供者。读值旁的来源、单位、采集时间及 `stale` 一同决定其含义。缺失和过期的值应保持相应状态，尤其是逐颗显存温度、风扇 RPM 和外部 PSU 电流。

### V/F 草稿与服务端预览

从合成的 256 点模板开始，把 900 至 950 mV 范围的目标频率设为 1800 MHz。前四条命令只处理指定文件，最后一步在选卡上调用只读规划器。

```sh
isgctl vf export --template --output "$run/template.json"
isgctl vf import --input "$run/template.json" --output "$run/curve.json"
isgctl vf edit --curve "$run/curve.json" \
    --edit '{"op":"flatten","selection_mv":[900,950],"target_mhz":1800}' --output "$run/edited.json"
isgctl vf export --curve "$run/edited.json" --output "$run/export.json"
democtl --json vf preview --device "$gpu" --curve "$run/export.json" > "$run/preview.json"
```

曲线文件以 `points` 保存 `mv`、`base_mhz`、`offset_mhz`，可附上 `lock`。导入后可用 `isgctl --json vf import --input FILE` 查看数据。`vf preview` 需要 256 点。`target_mhz` 是草稿目标，`plan.predicted_mhz` 是服务按可用 NVML 偏移和可选锁帽计算的预计频率。逐点误差、最大绝对误差、RMS、钳位说明和限制随结果返回。模板及预览都不能作为该卡的实测 V/F 表。旧版 `vf edit` 的无输出文件调用及 `vf plan` 仍可使用。[控制协议](SPEC.md#单位vf-与保护)

### 风扇编辑与预览

```sh
isgctl fan edit --node 35=0 --node 60=45 --node 85=90 --mode linear \
    --hysteresis-c 3 --interval-ms 1000 --zero-auto --output "$run/fan.json"
isgctl --json fan preview --policy "$run/fan.json" --temp-c 35,60,58,80
isgctl fan edit --policy "$run/fan.json" --mode step --output "$run/fan-step.json"
democtl fan status --device "$gpu"
```

预览使用真实风扇控制算法处理温度序列。默认按策略的刷新间隔推进时间，按 0 号通道、0–100% 的假定范围计算。可用 `--index`、`--min-percent`、`--max-percent` 和 `--step-ms` 指定其他条件。`request: null` 表示该点没有发出新指令。若有请求且其 `percent` 为 `null`，则表示交还自动控制。逐扇策略可用 `fan configure --device BDF --index N --policy FILE` 提交，设备和通道应先从 `probe-caps` 与 `fan status` 核对。

### 设置试用与配置槽位

在新建的驱动 570 模拟环境中，先确认当前选卡的功率范围，再试用 200 W 并主动回滚。CLI 的功率输入使用 mW。只有服务回报待确认，当前数据和目标符合预期时，才使用同一事务号执行 `confirm`。

```sh
democtl --json probe-caps --device "$gpu"
tx="demo-power-$(date +%s)"
democtl --json apply --device "$gpu" --transaction "$tx" --timeout-s 30 --power-mw 200000
democtl --json status --device "$gpu"
democtl --json reset --device "$gpu"
democtl --json status --device "$gpu"
```

桌面的配置页可给槽位命名，例如 `demo`，用 `Capture current settings` 读取当前设置并保存。对应的 CLI 操作如下。导出文件包含版本、名称、BDF、UUID 和设置列表；导入后仍须单独试用。开机槽位由 `profile set-startup --device BDF --name NAME` 选择，`--clear` 清除选择；只读查看当前开机槽位、启动抑制或维护状态可使用 `profile status --device BDF`，查看看门狗阶段与倒计时可使用 `watchdog-status --device BDF`。

```sh
democtl --json profile list --device "$gpu"
democtl --json profile status --device "$gpu"
democtl --json watchdog-status --device "$gpu"
democtl --json profile show --device "$gpu" --name demo > "$run/profile.json"
democtl --json profile save --profile "$run/profile.json"
```

### 六种模拟场景

使用带写权限的模拟连接。每次只选一个场景。CLI 的回执包含选卡、场景名和已经执行的步骤数。可同时在桌面观察变化，再用 `isg-sim inspect` 从独立设备进程核对状态和操作记录。

| 名称 | 观察位置与结果 |
|---|---|
| `thermal-cycle` | 风扇页和温度历史。输入从 40 °C 升至 74 °C 再降温，72／70 °C 时目标仍为 74%，至 69 °C 才下降。 |
| `pin-imbalance` | 保护页的六路电流、持续时间、事件和功率上限。本演示的默认功率为 240 W，设备下限为 200 W，75% 为 180 W，保护目标受下限约束至 200 W。 |
| `stale-telemetry` | 核心温度及连接器电流的采集时间与时效。一个源停止更新时仍可分别查看其他源的状态。 |
| `watchdog-timeout` | 待确认事务和设备记录。服务对模拟卡试用频偏，在第 999 ms 核对试用仍有效，到第 1000 ms 检查回退。 |
| `external-fan` | 风扇所有者与独立设备回读。外部控制者设定的手动 77% 应保留。 |
| `driver-mix` | 能力枚举的精确作用域。最终现代偏移只读，旧式图形偏移可写，旧式显存偏移只读。模拟库符号与虚拟时钟由各卡共享。 |

```sh
democtl --json sim-scenario --device "$gpu" pin-imbalance
democtl --json safeguard status --device "$gpu" --detail
democtl --json safeguard ack --device "$gpu"
isg-sim inspect --socket "$run/device.sock" > "$run/device-after.json"
```

确认告警只记录操作者已看过当前事件。生效的安全功率上限继续执行，新的告警需要再次确认。重复演示可使用新的 `mktemp` 目录重新初始化设备。若复用同一设备状态目录，模拟器会载入上次的设置、故障和操作记录。

### 模拟 AMD 场景与故障注入（`0000:7e:00.0`）

连接到 `isgd --sim` 时，进程内还会暴露模拟 AMD 设备 `0000:7e:00.0`（即使未启动 NVML `isg-sim` 也独立可用）。管理员可通过类型化 `isgctl sim-inject --device 0000:7e:00.0`（或桌面 **Simulator → AMD simulator (0000:7e:00.0)** 面板）触发全部 6 种预设 AMD 模拟场景或细粒度故障，完全不触碰实体只读 `amdgpu-sysfs`：[AMD 模拟控制与故障注入](V04-AMD.md#simulated-controls)

| `--amd-scenario` 名称 | 预期效果 |
|---|---|
| `overdrive_clamp` | 收窄模拟 OverDrive 范围与步长，用于对比严格拒绝（`-32602`）与 `--clamp` 钳位。 |
| `read_unsupported` | 使 `amd.tuning.read` 返回 `-32004`，并将 OverDrive 配置观测通道标为 `unsupported`。 |
| `write_unsupported` | 恢复只读回读，同时使 `amd.tuning.write` 原子返回 `-32004`。 |
| `device_loss` | 模拟 `0000:7e:00.0` 离线（从清单消失、请求报 `-32005`、运行中模拟压测转为 `device_lost`）。 |
| `generation_change` | 使 `0000:7e:00.0` 以新代次上线，令旧绑定报 `-32010`（`stale`）同时保留新绑定配置。 |
| `reset` | 恢复默认能力、设置、UUID（`SIM-AMD-7E00`）与无故障在线状态。 |

```sh
democtl --json sim-inject --device 0000:7e:00.0 --amd-scenario overdrive_clamp
democtl --json sim-inject --device 0000:7e:00.0 --amd-read-fault unsupported --amd-write-fault permission
democtl --json sim-inject --device 0000:7e:00.0 --clear-faults
```

## 录制与离线回放

在新启动的隔离模拟服务中，从同一终端运行下列命令。先开始录制，再触发一次插口电流不均或独立压测，最后停止并把完整 JSONL 导出至客户端文件。录制前一节演示后已保留功率钳位的设备时，请先重新建立模拟状态，以便时间线捕捉到一次新的触发。`record start` 默认沿用 `v1`（线缆省略 `"version"`，与 v0.3／v0.4 完全兼容）；需在同一时间线中记录多厂商 `gpu_observations` 与独立 `stress_status` 时，显式传入 `--format v2`：

```sh
# 1. 默认 v1 录制（遥测帧、Safeguard+、Scanner 与缺口）
democtl --json record start --max-duration-secs 60 --max-bytes 8388608
democtl --json sim-scenario --device "$gpu" pin-imbalance
democtl --json record status
democtl --json record stop --output "$run/session.jsonl"

# 2. v2 录制（额外包含多厂商 gpu_observations 与独立压测 stress_status）
democtl --json record start --format v2 --max-duration-secs 120 --max-bytes 8388608
democtl --json record stop --output "$run/session-v2.jsonl"
```

服务端返回 `recording_id`、`active`、`bytes` 和 `dropped`（v2 另返回 `version: 2`）。默认上限是 300 秒与 8 MiB，可设时长 1–86,400 秒、容量 1,024 字节–64 MiB。满额时按完整行移除旧记录。生产者队列拥塞或记录被淘汰会累计丢失数，时间线中的 `gap` 标出缺口。录制、停止需要写权限，已停止录制的按页读取只需监控权限。服务自己管理文件与数字 ID，保留最近两份。需长期留存的录制请立即导出。`record stop --output` 在客户端分批下载，收齐并校验后才提交目标文件。也可用停止回执中的 ID 稍后下载，例如 `democtl --json record download --recording-id "$id" --output "$run/session-copy.jsonl"`。

一行 `RecordingLine` 对应一个带 `at_mono_ns` 的事件。`frame` 含总线代次、帧号和逐源样本。`safeguard` 含设备、插口和功率上限。`scanner` 含任务状态。v2 另含多厂商 `gpu_observations` 与独立压测 `stress_status`（`vf.write`／`amd.tuning.write` 后立即补采，且完整记录 GPU 从有到无的 `1 -> 0` 消失事件）。`gap` 含丢失数。录制文件可含设备与通道标识，严禁在同一文件内混用 v1 与 v2 行。对外分享验机结论可使用 `accept --json` 的脱敏报告。HID 验证器接收的是另一种 JSONL，含字节报告和输入类型。[HID 输入示例](PLUGINS.md#用核心包验证四种合成输入) · [v0.4 命令行录制说明](V04-CLI.md#v2-录制与离线回放)

一旦得到文件，下列命令可在没有运行守护进程的电脑上执行。相对时间从第一条保留事件开始。`--seek-ms` 与 `--position-ns` 二选一。`--json` 不指定游标时列出全时间线。指定游标则返回此前最近的事件及当时可用的帧（v2 同时返回游标处的 `gpu_observations` 与 `stress_runs`）。超过末尾取最后时刻，同一时刻取最后事件。`gap` 与下一帧或下一条观测之间的读数为空。

```sh
isgctl --json record replay "$run/session.jsonl" --seek-ms 5000
isgctl --json record replay "$run/session.jsonl" --position-ns 0
isgctl record replay "$run/session.jsonl" --export json > "$run/metrics.json"
isgctl record replay "$run/session.jsonl" --export prometheus > "$run/metrics.prom"
isgctl record replay "$run/session-v2.jsonl" --export json > "$run/metrics-v2.json"
isgctl record replay "$run/session-v2.jsonl" --export prometheus > "$run/metrics-v2.prom"
isg-gui --replay "$run/session-v2.jsonl"
```

导出选择游标所在的快照，缺省使用录制末尾。v1 导出保持原有格式，该时刻没有可用帧时提示缺少帧。v2 导出同时支持纯 AMD（零 `Frame` 事件）与混合 NVIDIA＋AMD 录制：JSON 导出包含 `version: 2`、`cursor_mono_ns`、`frame`（可为 `null`）、按游标评估新鲜度（`fresh`）的 `gpu_observations` 与 `stress_runs`；Prometheus 导出按需输出 `isg_telemetry_{fresh,value}`、`isg_gpu_observation_{fresh,value}`（保留 `0` 值，省略过期或非 `ok` 数值）、`isg_stress_*` 及严格分列的 `isg_stress_vram_gib_s`／`isg_stress_interconnect_gb_s`。历史读数保留实际采集时间和原有 `stale`，回放还按游标重新判断 TTL。年龄恰好到期也显示过期。

`isg-gui --replay FILE` 可从普通 X11 或 Wayland 桌面直接打开本地 v1 或 v2 文件（此时仅显示 **Replay** 并隐藏在线控制）。连接在线守护进程时，**Replay** 顶部提供 **Live recording** 区，支持选择 `v2 (GPU observations + stress)`（默认）或 `v1 (legacy)`、设置 `Max duration`／`Max size` 与可选 `Save to (optional)`、点击 **Start recording**／**Stop recording**／**Refresh status**，并一键 **Download & open in Replay** 在后台按页拉取并打开；无需选中 NVML 卡且不影响看门狗。在下方 **Offline replay** 可输入 **Recording file** 并点击 **Open**，或把本地 JSONL 拖入该页；用 **Play**、**Pause** 或 **Position** 移动游标，点击 **Events** 中的事件时间，或用 **Previous Safeguard+**／**Next Safeguard+**、**Previous gap**／**Next gap**、**Previous stress event**／**Next stress event** 跳转。独立回放只读取本地文件，支持最大 64 MiB 的常规文件、每行最多 1 MiB，最多 131,072 行。[录制协议](V03-SCANNER-PLUGINS-SPEC.md#验机与录制) · [v0.4 桌面回放与录制](V04-GUI.md#离线回放)

## 桌面操作

实时桌面可用 `isg-gui [--socket PATH] [--readonly] [--theme system|dark|light] [--no-notifications]` 启动。切卡时以 BDF、UUID 和设备代次核对草稿，侧边栏草稿红点覆盖 **Dashboard**、**AMD tuning**、**V/F curve**（含标量与精确模式）、**Fans** 与 **Profiles**（纯 AMD 主机同样生效）。断线重连会重新获取身份、设备和样本，未确认的写入结果可从当前状态与设备回读中查证。

1. **主控台（Dashboard）**。核对顶部选卡、连接角色和模拟标志。频偏以 MHz 显示，功率和温度以对应控件的单位显示。仅对当前设备可用的字段建立草稿。联动功率／温度及其优先级属于编辑规则。试用后观察配置回读和倒计时，确认只对当前待决事务生效。到期由服务端执行回退，关闭窗口不影响看门狗。
2. **V/F 编辑器（V/F curve）**。顶部提供 **Scalar planner (v0.3)**（默认）与 **Exact V/F table (v0.4)** 模式切换。标量模式下横轴为电压 mV、纵轴为频率 MHz，支持点击或拖动节点、Shift 点击选区间、Shift 拖动框选、`Flatten`、`Fit`、按 L 切换锁帽并比较目标线、预测线、最大误差与 RMS；精确模式按独立 `gpu.inventory` 绑定读取 NVIDIA 精确 Base/Current V/F 表、展示来源与缓存年龄、提供 **Copy JSON**（实体明确提示 `-32004` 不受支持；模拟器支持稀疏暂存与 **Reset all to Base (0 MHz)**），并屏蔽旧版 `Ctrl+R`／`Ctrl+Enter` 快捷键。[精确 V/F 表操作](V04-GUI.md#精确-vf-表vf-curve--exact-vf-table-v04)
3. **风扇编辑器（Fans）**。先选实际通道，再增删或拖动温度／占空比节点。比较 `Linear`、`Step` 及冷却迟滞，设置刷新间隔、强制刷新与零需求时交回自动。提交前检查设备允许的手动范围。观察“固件自动”“服务持有”“外部手动”及无法回读的状态，需要释放时使用 `Return to firmware`。
4. **供电保护（Safeguard+）**。按接头区分六路电流、固件告警和软件阈值。分别核对接头绑定、当前数据时效、默认功率、设备下限、已配置功率及保护上限。`Acknowledge events` 登记已读状态。
5. **配置槽位（Profiles）**。选择当前设备的槽位，在指定路径导入或导出 JSON。先检查 BDF、UUID、设置字段，再保存，随后试用并确认（存在未保存暂存时侧边栏亮起草稿红点）。开机槽位、启动抑制与维护模式由服务返回。配置导入文件与 V/F 草稿文件使用不同结构。
6. **模拟面板（Simulator）**。连接到 `isgd --sim` 时可见，同时包含 **Simulator scenarios**（上述 6 项 NVML 预设）与 **AMD simulator (0000:7e:00.0)**（即使未选中 NVML 卡也独立渲染，提供全部 6 项 AMD 预设一键按钮与 `Temperature`／`Stale`／`Clear faults` 快速故障注入）。管理员可执行触发，监控或 `--readonly` 用户仅观察结果。
7. **OC Scanner**。观察锚点、量子、测试置信度及取消后的恢复。候选可与当前 V/F 草稿对比，确认导入后仍要单独试用。[扫描操作](OC-SCANNER.md)
8. **Plugins**。选择提供者可查看版本、轮询延迟、连接状态及各测点的时效。只读 PSU 输入区按所选 GPU 和插口展示。[提供者和 HID 读数](PLUGINS.md)
9. **GPU stress**。独立 GPU 观测与计算压测页，支持按设备绑定读取 NVIDIA 与 AMD 遥测（**GPU observations** 提供 **Status** 与 **Group** 筛选栏，其中 9 项 `clock_reason_*` 指标在 **GPU observations** 筛选栏中归属 **Clocks** 分组，在 **Telemetry** 图表组件中归类至 **Throttling** 分组），并由管理员启动或取消独立的 `VRAM`／`Interconnect` 压测（支持 **Copy Run ID** 一键复制 64 位十进制编号，在 **Run ID** 输入框按回车键立即轮询）。该页独立选卡且不修改频率、功率、风扇或 V/F 设置，并刻意屏蔽 `Ctrl+F`、`Ctrl+Enter`、`Ctrl+R` 等全局快捷键以免误触提交压测。[v0.4 桌面 GPU 观测与压测](V04-GUI.md)
10. **AMD tuning（AMD OverDrive tuning）**。通过独立 `gpu.inventory` 枚举 AMD 设备绑定并读取 OverDrive 频率上下限、电压偏移与 5 点风扇曲线，提供 **Copy JSON**。实体 AMD GPU 强制只读并提供管理员 **Verify physical write refusal**（核验 `-32004`）；模拟 AMD GPU 支持严格拒绝与 `--clamp` 对比并联动侧边栏草稿红点。[AMD 调参视图](V04-GUI.md#amd-overdrive-调参amd-tuning)
11. **Acceptance（GPU acceptance）**。在线按需执行 **Read-only (v04_readonly)**、**AMD v0.4 (amd_v04)** 或 **NVIDIA 6-step** 验机流程（绝不自动启动，可随时 **Cancel**），离线或在线均支持加载／粘贴 `AcceptanceReport` JSON、分色步骤查看、**Copy JSON** 与原子 **Export JSON**。[多厂商验机视图](V04-GUI.md#多厂商与只读验机acceptance)
12. **Replay**。在线连接时顶部提供 **Live recording**（v1/v2 启停、状态计数与一键 **Download & open in Replay**），下方 **Offline replay** 支持打开或拖入本地 v1/v2 JSONL 时间线，包含 **Previous gap**／**Next gap**、**Previous stress event**／**Next stress event**、独立压测结果与多厂商观测回放。[在线录制与离线回放](V04-GUI.md#离线回放)

实时桌面在会话 D-Bus 有 `org.freedesktop.Notifications` 服务时，向所选 GPU 的 Safeguard+ 应急动作、待确认试用和扫描终态发出通知。看门狗在剩余时间进入 10 秒及 3 秒区间时分别提醒，同一事务在同一区间只提醒一次。扫描完成、取消、中止或恢复失败按任务去重。用 `--no-notifications` 关闭。通知服务缺席时仍可从窗口读取同一状态，独立离线回放期间只在时间轴显示历史事件。自行构建时可用 `cargo build --locked -p isg-gui --no-default-features` 关闭 `desktop-notifications` 特性。

| 快捷键 | 用途 |
|---|---|
| Ctrl+F | 打开 V/F 视图（在 `GPU stress`、`AMD tuning`、`Acceptance` 与 `Exact V/F` 模式屏蔽） |
| Ctrl+Enter | 提交当前视图可应用的草稿（在 `GPU stress`、`AMD tuning`、`Acceptance` 与 `Exact V/F` 模式屏蔽） |
| Ctrl+R | 请求复位或回滚所选 GPU（在 `GPU stress`、`AMD tuning`、`Acceptance` 与 `Exact V/F` 模式屏蔽） |
| L | 在 V/F 标量编辑器切换活动点锁定 |

## 从界面状态定位问题

| 看到的状态 | 核对方法 |
|---|---|
| 套接字连接失败 | 确认客户端和守护进程使用相同的 `--socket`。系统服务可用 `systemctl status isgd.service` 和 `journalctl -u isgd.service -b` 检查本次启动。隔离演示的日志在 `$run/daemon.log` 和 `$run/sim.log`。 |
| 私有模拟服务报告套接字目录不受信 | 检查路径各级所有者及组／其他写权限（本地源码构建还须确保 `isg-compute-worker` 及其上级目录无组／其他写权限）。使用当前账户的私有运行时目录，或从源码根目录运行 `TMPDIR=/tmp bash docs/examples/sim-v04.sh`（v0.3 扫描／录制演示用 `XDG_RUNTIME_DIR=/tmp bash docs/examples/sim-v03.sh`），让演示在带 sticky 位的系统 `/tmp` 下创建专用的 0700 子目录。[v0.4 模拟脚本](examples/sim-v04.sh) · [v0.3 模拟脚本](examples/sim-v03.sh) |
| 已连接但写控件不可用 | 在同一桌面用户会话执行 `isgctl --json whoami`，自定义套接字需加相同的 `--socket`。核对组是否已随新登录生效、GUI 是否设置 `--readonly`，再查看选卡能力、维护状态和未决事务。 |
| 读数缺失或变为 stale | 在 `status` 或逐帧 `watch --json` 中核对同一流键的提供者、采集时间与 TTL。连接中断时先恢复服务，再等待该源产生新样本。 |
| 窗口未能打开 | 从普通用户已登录的桌面终端启动 `isg-gui`，查看错误输出，核对 X11 或 Wayland 会话和 GL 驱动。SSH 无头会话仍可用 `isgctl`。 |
| 断线后不确定试用是否成功 | 重新连接并核对同一 BDF、UUID、事务号、剩余时间及配置回读，确认当前状态后再决定是否提交新操作。 |

## EL 的 NSS 兼容策略

Rocky 9 的默认 `passwd` 和 `group` 查找顺序可为 `sss files systemd`。在 SELinux Enforcing 主机的实包升级中，即使 SSSD 已停止，原版 0.2 的 `isgd_t` 在查询身份时仍尝试遍历标记为 `sssd_var_lib_t` 的目录，产生了 `dir { search }` 拒绝。0.3 起（含已发布的 `0.4.0` 与筹备中的 `0.5.0` 核心 RPM）的主策略随核心 RPM 在优先级 200 安装，可独立处理该默认 NSS 配置，并继续附带 `isg_v02_nss.pp` 与 `v02-nss.sh`。只有在升级前仍需运行 0.2 旧服务，或有意回退至 0.2 时，才需要评估附带的 0.2 兼容模块。这个模块只授予 `isgd_t` 对 `sssd_var_lib_t`、`sssd_public_t` 两类目录的 `search` 权限。[兼容规则](../packaging/selinux/v02-nss.inc)

先用 `getenforce` 和 `grep -E '^(passwd|group):' /etc/nsswitch.conf` 核对现场配置。需要运行 0.2 时，在启动旧 `isgd` 或回退软件包**之前**加载兼容模块。以下命令在 Bash 和 0.4.0 发布下载目录执行。准备核心 RPM 和同一发布页的 `SHA256SUMS`。精简 EL 主机在升级核心包前就需要助手的 `flock`（util-linux 工具，Rocky 9 由 `util-linux-core` 提供）和 `cmp`（`diffutils`），缺少时先执行 `sudo dnf install util-linux diffutils`。示例核对必需命令和核心 RPM 的摘要，再把包中的两个文件提取到 root 专用目录，以便旧包运行期间仍可使用。

```bash
core_rpm=isg-0.4.0-1.el8.x86_64.rpm
keep=$(sudo mktemp -d /root/isg-v02-nss.XXXXXXXX)
helper="$keep/usr/share/isg/v02-nss.sh"
module="$keep/usr/share/selinux/packages/isg_v02_nss.pp"
(
    set -euo pipefail
    sudo sh -c '
        for tool in rpm2cpio cpio semodule flock cmp sha256sum; do
            command -v "$tool" >/dev/null || { printf "缺少命令 %s\n" "$tool" >&2; exit 1; }
        done
    '
    core_line=$(sha256sum -- "$core_rpm")
    grep -Fx -- "$core_line" SHA256SUMS
    sudo bash -e -o pipefail -c '
        cd -- "$1"
        rpm2cpio "$2" | cpio -id --quiet --no-absolute-filenames \
            ./usr/share/isg/v02-nss.sh ./usr/share/selinux/packages/isg_v02_nss.pp
    ' sh "$keep" "$(realpath -- "$core_rpm")"
    sudo test -s "$helper"
    sudo test -s "$module"
    sudo sh "$helper" install "$module"
    printf '保留的管理脚本为 %s\n' "$helper"
)
```

RPM 中的助手先用构建时写入的 SHA-256 核对 `.pp`，再以优先级 210 安装 `isg_v02_nss`。若策略存储的任何优先级已有同名模块，助手会中止，请与原策略管理员核对。助手把本次启用的模块原件保存在 root 专用的 `/var/lib/isg-v02-nss`。可以用下面的命令查看各层。[管理脚本源码模板](../packaging/selinux/v02-nss.sh)

```sh
sudo semodule -s targeted -lfull | awk '$2 == "isg" || $2 == "isg_v02_nss"'
```

**升级到 0.4.0。** 完成旧版基线读取后，用 DNF 在同一事务中升级核心包和已安装的桌面包（0.4.0 经 CI 验证的直接升级基线为 0.3.0；从 0.2.0 迁移时建议先经已校验的 0.3.0 过渡，再升至 0.4.0）。0.4.0 主策略（优先级 200）已装入后，用保留的助手撤下这次兼容模块。若已换终端，把 `helper` 设为安装时打印的完整路径。只有同名模块仅在优先级 210，且导出的当前模块与保存的原件逐字节相同，助手才会移除它。有其他优先级或内容变化时，保留现场策略并核对归属。重新启动原先活动的服务，在正常运行的服务上重新查询身份与设备。以实际升级和服务重启时间区分审计窗口，已发生的 AVC 保留其原始时间。[核心与桌面升级命令](../README.md#安装与升级)

```sh
(
    set -e
    rpm -q --qf '%{NAME} %{VERSION}\n' isg | grep -Fx 'isg 0.4.0'
    sudo sh "$helper" remove
    sudo systemctl try-restart isg-sim.service isgd.service
    isgctl --socket /run/isg/isgd.sock --json whoami
    isgctl --socket /run/isg/isgd.sock --json probe-caps
)
```

**有意回退到 0.2。** 先按上面的步骤用已校验的 0.4.0 核心 RPM（仍附带 `isg_v02_nss.pp` 与 `v02-nss.sh`）启用兼容模块；若当前主机正在运行 0.4.0，请先按[打包与降级说明](V04-PACKAGING.md)停止 `isg-compute.socket` 并确认 `isg-compute@*.service` 已退出，再到已核对 `SHA256SUMS` 的 0.2.0 发布包目录运行下列命令。旧服务仍需运行期间，保留兼容模块及提取的管理脚本。以后重新升级至 0.3／0.4 或移除 0.2 后，用该脚本的 `remove` 命令结束这次兼容窗口。

```bash
packages=(./isg-0.2.0-1.el8.x86_64.rpm)
if rpm -q isg-gui >/dev/null 2>&1; then
    packages+=(./isg-gui-0.2.0-1.el8.x86_64.rpm)
fi
sudo dnf downgrade "${packages[@]}"
```

## 维护与验收

`isgctl completions bash`、`isgctl completions zsh`、`isgctl completions fish` 将补全脚本写到标准输出，可按各自 shell 的方式加载。现有自动化可继续使用原有 `--json` 命令和默认 `watch` 的逐行格式。

模拟演示结束后关闭窗口，在原终端执行 `stop_demo`。先退出守护进程使其完成恢复，再停止虚拟设备。`$run` 内保留日志、曲线与状态供核对，确认无需留档后可删除该临时目录。

开发者可以在没有显示服务器时运行 `cargo test --locked -p isg-gui --test gui_interactions`。Linux 实窗验收从普通账户运行 `bash tests/run-gui-e2e.sh RELEASE_DIRECTORY`，使用 Xvfb、Mesa llvmpipe 和独立的 `isgd --sim`。`isg-gui --socket PATH --smoke-frames 60` 会在真实窗口渲染后输出 JSON，可核对 renderer、帧数、像素尺寸、连接、BDF、UUID 和角色。

| 验收环境 | 覆盖范围 |
|---|---|
| Rust 主工具链、MSRV `1.89.0`、静态门禁与 Lavapipe | `rust` 作业运行全量 Rust 测试、Clippy `-D warnings`、静态门禁与 Python 单元／变异套件（`test_check_*.py`、`test_check_physical_gpu_receipt.py`、`test_rehearse_release.py`、`test_installed_compute_unit.py`、`test_package_split_and_archive.py`、`test_release_checks.py`）以及 `isg-compute-worker` 全部 7 项 Mesa Lavapipe 软件 Vulkan 回归测试；并行 `msrv` 作业以 `Rust 1.89.0` 验证无头工作区与 `isg-gui` 最低支持版本编译兼容性。 |
| 模拟端到端与 Xvfb 桌面冒烟（`simulator` / `gui-smoke`） | `simulator` 覆盖 `v03_e2e.py`、`v04_e2e.py`（11 项基础用例 + 0.3.0/0.4.0 历史客户端）以及 root／非特权 `isg-admin` 两种身份的 `docs/examples/sim-v04.sh`；`gui-smoke` 在 Xvfb + Mesa llvmpipe 核对三种实时会话、键盘鼠标交互、Bash／Zsh／Fish 补全及 `isg-gui --replay <v2.jsonl>` 离线 v2 回放窗口（含 `Smoke` JSON `replay_version`／`replay_error`）。 |
| Rocky 8 原生用户态、Nehalem-v1 完整客体 | 预取锁定依赖后断网编译，检查五个 ELF（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`）的加载器、GLIBC 符号上限和 CPU 基线，在真实 v2 指令集条件下执行程序。 |
| Ubuntu 22.04、24.04、26.04 完整 VM | 每版构建核心／桌面 DEB（含 `desktop/check.py --installed-root`），运行 `scripts/test-deb-postinst-hygiene.sh` 负向账户卫生门禁，并检查已安装包 `v0.4.0 -> 0.5.0 -> v0.4.0` 升级回退、systemd 及卸载；Ubuntu 24.04 另覆盖 `v0.3.0 -> 0.5.0 -> v0.3.0` 的 `< 0.4.0` 降级触发回归及 `/usr/share/isg/compute-video-group.conf` 实机 `--allow-video-group` 往返核验。 |
| Rocky 8、9、10 官方容器 | 对同一套 EL8 RPM 运行 `scripts/test-rpm-pre-hygiene.sh`、安装、`v0.4.0 -> 0.5.0 -> v0.4.0` 升级回退（Rocky 8 另覆盖 `v0.3.0 -> 0.5.0 -> v0.3.0`）与卸载检查。SELinux 执行效果需在启用 Enforcing 的完整客体测量。 |
| UBI 8、9、10 公开容器 | 核心 `v0.4.0 -> 0.5.0 -> v0.4.0` 升级回退、已安装程序和策略注册必须通过。桌面 RPM 核对元数据及内容，查询当前公开仓能否解析所需能力。遇到缺少 `libxkbcommon-x11.so.0()(64bit)` 等依赖时记录受限项。完整桌面另在具备依赖的发行版验收。 |
| 资产汇总与发布预检（`assets`） | 汇总两份 RPM、六份 DEB、源码归档与 `SHA256SUMS`，核对源码包成员、最终 RPM/DEB 分包归属（`check-package-split.py`），并在真实构建产物上对 `0.4.0` 与 `0.3.0` 两个基线运行 `scripts/rehearse-release.py --preflight --candidate-sha256`。 |
| 已注册的完整 RHEL 8、9、10 | 手动工作流选择 `full_rhel`，在启用 SELinux Enforcing 的可丢弃主机检查安装、服务域、模拟服务及卸载（`v0.4.0` 与 `v0.5.0` 预发布筹备默认保持自托管 `full_rhel` 关闭，改用离线四台一次性虚拟机复验 Rocky 8／9／10 Enforcing 与 Ubuntu 24.04，见[四机终稿复验手册](V04-FOUR-MACHINE-REVERIFICATION.md)与[0.5 预发布说明](V05-PRERELEASE-NOTES.md)）。 |

main 工作流汇总两份 RPM、六份 DEB、一份源码和 `SHA256SUMS`。版本标签发布流程核对提交、检查结果（`release-checks.py` 按最新尝试作用域校验 Actions 作业并严格拦截任何最新失败或非零注解）和 main／tag 的五个 ELF（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`）摘要后创建 GitHub Release。可以在源码目录用 `bash scripts/verify-reproducible.sh OUTPUT_DIRECTORY` 运行独立双构建校验，输出目录选在检出目录外。[CI 工作流](../.github/workflows/linux.yml) · [标签发布工作流](../.github/workflows/release.yml) · [硬件验收表](HARDWARE-ACCEPTANCE.md) · [v0.4 打包与运行单元](V04-PACKAGING.md) · [0.5 预发布说明](V05-PRERELEASE-NOTES.md)
