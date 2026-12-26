# GPU 遥测与独立压力测试

## 一条命令验证模拟流程

在已安装 v0.4 核心包、Bash 和 Python 3 的 Linux 主机上，从仓库根目录（或已安装文档路径 `bash /usr/share/doc/isg/examples/sim-v04.sh`）运行示例。`isgd --sim` 仍沿用控制服务内核凭证写授权（仅允许 `root` 或会话已持有 `isg-admin` 组的账户，不以“客户端与服务同 UID”放行），因此启动和取消压测前须确保已加入 `isg-admin` 并**重新登录**使补充组生效（推荐在安装 v0.4 核心包后使用 `isg-admin` 账户；切勿直接以 `root` 运行普通用户可写的本地构建目录）。

```sh
bash docs/examples/sim-v04.sh
```

未设置 `ISG_BINDIR`（安装态）时，脚本从 `PATH` 解析 `isg-sim`、`isgd`、`isgctl`（回退到 `/usr/bin/isg-sim`、`/usr/sbin/isgd`、`/usr/bin/isgctl`），不单独预检工作进程；运行期由 `/usr/sbin/isgd` 或 `/usr/bin/isgd` 固定解析并校验核心包安装的 `/usr/libexec/isg/isg-compute-worker`（root 持有、`0755`）。

使用本地源码构建时，将 `ISG_BINDIR` 指向同时包含 `isgctl`、`isgd`、`isg-sim` 和 `isg-compute-worker` 的受信任目录（开发态的 `isgd` 解析同目录下的 `isg-compute-worker`）。服务会**有意强制**路径与可执行文件权限检查：工作进程与套接字/状态路径的每一级非 root-sticky 上级目录均须归 `root` 或当前有效 UID 持有且不可组写/他写（`mode & 0o022 == 0`），`isg-compute-worker` 还须为常规可执行文件且无组写/他写或 setuid/setgid 位（`mode & 0o6022 == 0`）。在默认使用用户私有组（UPG）`umask 0002` 的发行版（如 Ubuntu 24.04）上，`git clone` 与 `cargo build` 生成的 `0775` 目录和二进制文件会被上述安全检查拒绝（导致模拟压测以 `worker_exit` 终止）。从源码检出构建前请先执行 `umask 022` 再克隆和构建，或对已有检出路径、上级构建目录、`target` 目录及 `isg-compute-worker` 执行 `chmod go-w`；`TMPDIR` 也须位于满足同样检查的目录下（例如默认的 `/tmp` 或 `/run/user/$UID`）。若确需以 `root` 演练本地构建程序，切勿直接指向用户目录，须先将四件程序以 `0755` 安装到 root 持有且仅 root 可写的目录后再运行。

脚本在临时套接字上启动 `isg-sim serve --family modern-pair --driver 570`（提供两张模拟 NVIDIA 卡：`0000:21:00.0` 与 `0000:42:00.0`）和 `isgd --sim`（进程内另枚举一张模拟 AMD 卡 `0000:7e:00.0`），输出 JSON 报告。它核对模拟 AMD 与双模拟 NVIDIA 设备同时被枚举且读数归属与单位完整，在模拟 NVIDIA 卡上完成一项要求比对 4,096 个 32 位结果的显存测试、取消另一项较长的互联测试，并再次查询两项任务的最终结果；最后通过 `isg-sim inspect` 核对所检查的两张模拟 NVIDIA 设备设置在测试前后一致，且模拟器写入日志为空。

## 选取设备并读取遥测

`isgctl` 默认连接 `/run/isg/isgd.sock`。设置 `ISG_SOCKET` 可改用其他控制套接字，命令行的 `--socket PATH` 优先。若要逐条操作，请按使用手册启动独立模拟器，然后在同一终端沿用其中的 `$run` 目录。[启动隔离模拟器](USER-GUIDE.md#启动隔离模拟器)

```sh
export ISG_SOCKET="$run/control.sock"
isgctl --socket "$ISG_SOCKET" --json whoami
isgctl --sim telemetry inventory
isgctl --sim telemetry gpu
```

在运行下面的模拟压力测试或调参命令前，确认 `whoami` 的 `sim_mode` 和 `can_write` 都为 `true`。遥测（`telemetry inventory`、`telemetry gpu`）、压力测试（`stress`）、精确 V/F 表（`vf read`、`vf write`）与 AMD 调参（`amd-tuning read`、`amd-tuning write`）命令带上 `--sim` 后只接受模拟服务，省略时使用所连接服务的实际模式；旧版标量 `vf edit|preview|import|export|plan|apply` 与 `reset` 仍拒绝 `--sim`。读取清单、遥测、调参状态及查询任务只需读权限，启动／取消任务与模拟写入沿用控制服务现有的写授权，模拟模式也一样。

`isgctl [--sim] telemetry inventory [--device <BDF>]` 通过轻量 `gpu.inventory` 仅返回各卡已核验的 `binding`、`provider` 与空的 `readings: []`，不读取传感器或 DRM 连接器；不带 `--device` 时列出全部可见 GPU。`telemetry gpu` 在多卡遥测超过单个回复的 64 KiB 上限时，也会在同一连接上先取设备清单，再按 PCI 地址逐卡读取，全部设备身份和模式核对成功后才输出结果。各条读数保留自己的采样时间。下例从模拟设备列表中选取第一块 NVIDIA 卡的完整 PCI 地址（BDF），再读取该卡。

```sh
gpu=$(isgctl --sim --json telemetry gpu | python3 -c '
import json, sys
cards = json.load(sys.stdin)["devices"]
print(next(d["binding"]["bdf"] for d in cards if d["binding"]["vendor"] == "nvidia"))')
isgctl --sim --json telemetry gpu --device "$gpu"
```

每个 `devices[]` 条目都有提供者 `provider`，以及由 `vendor`、`bdf`、可选的 `uuid` 和服务分配的设备代次 `generation` 组成的设备身份。成功枚举但没有可见 GPU 时，`devices` 为空。若用 `--device` 指定的 BDF 已经消失，服务会返回设备丢失错误（`-32005`）。每条读数用 `key` 中的 `provider`、`device_id`、`channel_id`、`metric`、`unit` 标识。同一卡上可以同时有正常和不可用的读数，请逐条看 `status`。状态为 `ok` 且 `value` 为 `0` 表示测得零值，`value` 为 `null` 表示没有数值，表格中显示为 `-`。采样时间及其依据见 `collected_at_mono_ns`、`time_basis`，有效期见 `ttl_ns`；默认文本表格按 `SOURCE`、`CHANNEL`、`METRIC`、`VALUE`、`UNIT`、`STATUS`、`MONOTONIC ns`、`TIME BASIS`（`direct_read`／`source_sample`／`unknown`）、`SEQ`（十进制序号或 `-`）与 `TTL ns` 分列输出（`--json` 线缆结构保持不变）。

## 启动、查询和取消压力测试

保存 `stress start` 返回的完整 `run_id`。它是非零的 64 位无符号整数，最大为 18,446,744,073,709,551,615。下例用 Python 按整数解析 JSON，再把十进制数字原样传给 CLI。若经 JavaScript 的 `Number` 转换，超过 9,007,199,254,740,991 的运行编号可能失去精度。

```sh
start=$(isgctl --sim --json stress start --device "$gpu" --workload vram \
    --expected-min-work 4096 --timeout-ms 10000 --seed 42)
run_id=$(printf '%s\n' "$start" | python3 -c 'import json, sys; print(json.load(sys.stdin)["run_id"])')
isgctl --sim --json stress status --device "$gpu" --run-id "$run_id"
```

`--workload` 可选 `vram`（显存）或 `interconnect`（主机与设备互联）。`--expected-min-work` 接受 1 至 1,073,741,824 个字，`--timeout-ms` 接受 1 至 3,600,000 毫秒。可选的 `--seed` 接受 0 至 4,294,967,295，默认 1。每次压力测试命令都会重新解析该 BDF 的当前设备身份，并核对回包中的身份和模式。查询与取消还会核对运行编号。服务重启或设备代次变化后，原绑定和运行编号失效，即使再次看到相同的 BDF 或 UUID，也需要使用新任务的编号。

要中止运行中的任务，用同一编号请求取消，随后查询状态，直到 `termination_reason` 有值。若短任务在取消前已完成，最终结果可能是 `completed`。

```sh
isgctl --sim --json stress cancel --device "$gpu" --run-id "$run_id"
isgctl --sim --json stress status --device "$gpu" --run-id "$run_id"
```

若目标 GPU 在运行期间掉线（`-32005`）或同 BDF 换卡，`stress status` 与 `stress cancel` 支持附加 `--binding <JSON|@FILE|->`（例如传入 `stress start` 保存的 `@job.json`），通过 `whoami` 核对模式后直接按原绑定检索已保留的终态证据与部分已完成工作量。

## 读写 NVIDIA 精确 V/F 表与 AMD 调参

`isgctl` 为 `vf.read`、`vf.write`、`amd.tuning.read` 与 `amd.tuning.write` 提供原生子命令；默认先通过同连接 `gpu.inventory` 解析目标 BDF 的完整绑定并在发包前核对厂商，也支持 `--binding <INPUT>`（内联 JSON、文件路径、`@FILE` 或标准输入 `-`，接受 `GpuBinding`、`GpuObservation`、`GpuObservations` 以及对应命令的 `VfResult`／`AmdTuningState`）固定既有绑定并经 `whoami` 核对模式。命令不可同时对 `--binding` 与 `--points` 或 `--tuning` 传入 `-`；`--json` 按线缆结构单行输出，默认文本输出会对 `provider`、`uuid` 与 `source` 执行控制字符净化。

```sh
# 1. NVIDIA 精确 V/F 表（实体 NVML 返回 -32004 unsupported；模拟器支持 graphics 域读写）
isgctl --sim vf read --device "$gpu" --domain graphics --table base
isgctl --sim --json vf read --device "$gpu" --domain graphics --table current > vf-before.json
isgctl --sim --json vf write --device "$gpu" --domain graphics --point 128=-15
isgctl --sim --json vf write --device "$gpu" --points '[{"index":128,"offset_mhz":0}]'

# 2. AMD OverDrive 调参（实体 amdgpu 仅支持只读 amd-tuning read；写操作仅限模拟器）
isgctl --sim --json amd-tuning read --device 0000:7e:00.0 > amd-state.json
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --core-min-mhz 600 --core-max-mhz 2500 --voltage-offset-mv -25 \
    --fan-point 35=10 --fan-point 50=30 --fan-point 65=55 --fan-point 80=80 --fan-point 95=100
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --tuning @amd-state.json --voltage-offset-mv -15
isgctl --sim --json amd-tuning write --device 0000:7e:00.0 \
    --tuning @amd-state.json --voltage-offset-mv -200 --clamp
```

- **`vf read`**：`isgctl [--sim] vf read --device <BDF> [--domain <graphics|memory|crossbar|system|video>] [--table <current|base>] [--binding <INPUT>]`（默认 `graphics` 与 `current`）。
- **`vf write`**：`isgctl [--sim] vf write --device <BDF> [--domain <graphics|memory|crossbar|system|video>] (--point <INDEX=OFFSET_MHZ>... | --points <INPUT>) [--binding <INPUT>]`；`--point` 与 `--points` 互斥，接受 1 至 256 个不重复的 `0..=255` 索引，CLI 强制核验回包 `cached == false` 且每个已写索引的偏移与请求一致。
- **`amd-tuning read`**：`isgctl [--sim] amd-tuning read --device <BDF> [--binding <INPUT>]`。
- **`amd-tuning write`**：`isgctl [--sim] amd-tuning write --device <BDF> [--tuning <INPUT>] [--core-min-mhz <U32>] [--core-max-mhz <U32>] [--voltage-offset-mv <I32>] [--fan-point <TEMP_C=DUTY_PERCENT>]... [--clamp] [--binding <INPUT>]`。不传 `--tuning` 时四类参数必填且须提供恰好 5 个 `--fan-point`；传入 `--tuning`（`AmdTuning` 或 `AmdTuningState`）时各标量参数仅覆盖对应字段，若同时传 `--fan-point` 仍须给出全部 5 个锚点。默认严格拒绝越界或非步长对齐请求（`-32602`）并核对回包与请求完全一致；显式传 `--clamp` 时由模拟器按设备范围与步长钳位并返回实际生效设置。
- **模拟 AMD 故障注入（连接 `isgd --sim`）**：`isgctl sim-inject --device 0000:7e:00.0` 在保留原有 `--fault <INPUT>` 原始 JSON 入口的同时，提供互斥的类型化参数并纳入 Bash／Zsh／Fish 补全（命令在 I/O 前拒绝顶层 `--sim`，仍由守护进程校验模拟模式与写权限）：
  - `--amd-scenario <overdrive_clamp|read_unsupported|write_unsupported|device_loss|generation_change|reset>`：触发预设 AMD 模拟场景。
  - `--amd-read-fault <KIND>` 与 `--amd-write-fault <KIND>`（二者可组合使用，取值 `none|invalid|unsupported|permission|unavailable|device_lost|conflict|timeout|stale|readback|io|internal`）：构造 `amd_tuning_fault` 读写故障。
  - `--amd-tuning-caps <INPUT>`：传入自定义 `AmdTuningCaps` JSON（内联、文件、`@FILE` 或 `-`）。
  - `--clear-faults`：清除所有已注入的模拟故障。
  ```sh
  isgctl --json sim-inject --device 0000:7e:00.0 --amd-scenario overdrive_clamp
  isgctl --json sim-inject --device 0000:7e:00.0 --amd-read-fault unsupported --amd-write-fault permission
  isgctl --json sim-inject --device 0000:7e:00.0 --clear-faults
  ```
  上述故障注入完全留在模拟器内存中，不影响实体只读 `amdgpu-sysfs`。[AMD 模拟控制与故障注入](V04-AMD.md#simulated-controls) · [NVIDIA 精确 V/F 表](V04-NVIDIA.md)

- **只读看门狗与启动保护状态查询**：新增只读子命令 `isgctl watchdog-status --device <BDF>`（调用 `watchdog-status` RPC，校验设备与截止时间一致性）与 `isgctl profile status --device <BDF>`（调用 `bootguard-status` RPC，返回 `startup_profile` 与 `inhibited` 状态）。两条命令均支持 `--json` 与 `FIELD`/`VALUE` 文本表、已纳入 shell 补全，且在 I/O 前拒绝 `--sim`（如需读取模拟服务状态，直接通过 `--socket` 或 `ISG_SOCKET` 连接 `isgd --sim` 即可）。
  ```sh
  isgctl --json watchdog-status --device "$gpu"
  isgctl --json profile status --device "$gpu"
  ```

## v2 录制与离线回放

`isgctl record start` 默认沿用 `--format v1`（线上省略 `"version"` 字段，与 v0.3／v0.4 守护进程和客户端完全向后兼容）。需在同一 JSONL 时间线中记录多厂商 `gpu_observations` 与独立 `stress_status` 时，显式指定 `--format v2`：

```sh
isgctl --json record start --format v2 --max-duration-secs 120 --max-bytes 4194304
# 在录制期间执行一次或多次独立压测后停止并原子下载
isgctl --json record stop --output "$run/v2-session.jsonl"
# 无需守护进程即可离线查看全时间线、按游标定位或导出 JSON / Prometheus
isgctl --json record replay "$run/v2-session.jsonl"
isgctl --json record replay "$run/v2-session.jsonl" --position-ns 0
isgctl --json record replay "$run/v2-session.jsonl" --seek-ms 500
isgctl record replay "$run/v2-session.jsonl" --export json > "$run/v2-metrics.json"
isgctl record replay "$run/v2-session.jsonl" --export prometheus > "$run/v2-metrics.prom"
```

- 请求 `--format v2` 时，CLI 要求守护进程回执确认 `version == 2`（旧版守护进程拒绝未知字段并返回 `-32602`）；`record stop --output` 与 `record download` 在原子落盘前完整校验 JSONL 与版本一致性。
- 离线 `record replay` 对 v1 文件保持原有 4 字段／6 字段 JSON 格式及 `--export json|prometheus` 逐字节兼容；对 v2 文件输出 `version: 2`、游标处的 `gpu_observations`（`captured_at_mono_ns` 与多厂商 `observations`，遇 `gap` 失效）与 `stress_runs`（每条含 `at_mono_ns`、`position_ns`、完整 `status` 与 `gap_after`，终态在后续 `gap` 后保留，非终态标记 `gap_after: true`），并在人类可读表格中分列 `VRAM (GiB/s)` 与 `INTERCONNECT (GB/s)`。
- **v2 `--export json|prometheus`**：同时支持纯 AMD（零 `Frame` 事件）与混合 NVIDIA＋AMD 的 v2 录制（仅在游标处 `frame`、`gpu_observations` 与 `stress_runs` 全部为空时返回输入错误）。v2 JSON 导出包含 `version: 2`、`cursor_mono_ns`、`frame`（可为 `null`）、按游标评估新鲜度（`fresh`）的 `gpu_observations` 及 `stress_runs`；v2 Prometheus 导出按需输出 `isg_telemetry_{fresh,value}`、`isg_gpu_observation_{fresh,value}`（保留 `0` 值，省略过期或非 `ok` 数值）、`isg_stress_{passed,completed_work,expected_min_work,data_errors,gap_after}` 以及严格分列的 `isg_stress_vram_gib_s`／`isg_stress_interconnect_gb_s`（搭配 `--json` 时封装为 `{"format":"prometheus","metrics":"..."}`）。[录制协议与时间线](V04-GPU-COMPUTE-SPEC.md) · [桌面离线回放](V04-GUI.md#离线回放)

CLI 退出码为 0 表示本次请求收到有效响应。`termination_reason` 为 `null` 表示任务尚未结束，此时 `passed` 为 `false`。在 Vulkan 上，工作进程等待 fence 完成，读回结果并逐个与 CPU 独立计算的参考值比对。`completed_work` 统计已比对的 `u32` 数量，`data_errors` 统计其中的不匹配数。只有终止原因为 `completed`、`completed_work` 达到正数 `expected_min_work` 且 `data_errors` 为零，`passed` 才为 `true`。`cancelled`、`timed_out`、`data_mismatch` 等终态也会保留已比对的数据量。

## 判读带宽和硬件结果

| 负载 | JSON 字段 | Vulkan 工作进程的测量依据 |
| --- | --- | --- |
| `vram` | `vram_gib_s`（GiB/s） | 每个已比对的字计 4 字节读和 4 字节写。以 GPU 在计算派发前后记录的时间戳计时，字节数除以秒数再除以 2³⁰。 |
| `interconnect` | `interconnect_gb_s`（十进制 GB/s） | 每个已比对的字计 4 字节上传和 4 字节下载。主机从提交开始计时，直到 fence 完成并对读回缓冲区执行缓存失效处理。字节数除以往返秒数再除以 10⁹。 |

`measurement` 给出 `bytes`、各批次计时合计 `elapsed_ns`，以及 `time_basis`（`device_timestamp` 或 `host_round_trip`）。另一种负载的带宽字段为 `null`，有效计时缺失时对应的带宽也为 `null`。模拟任务标为 `simulated: true`、`backend: "simulator"`，`measurement` 和两种带宽都为 `null`。

实机验收需要目标显卡、配套驱动与 Vulkan ICD，以及工作进程可访问的渲染节点。在该卡上实际运行后，核对设备身份、`simulated: false`、`backend: "vulkan_hardware"` 和最终判定。单独的软件 Vulkan 自检验证软件 ICD 上的计算与读回。[工作进程配置与验证](V04-PACKAGING.md)

原有的可逆试用验收命令仍须选择一种模式。模拟验收用 `isgctl accept --sim` 或 `isgctl accept --mode sim`，实机验收用 `isgctl accept --hardware` 或 `isgctl accept --mode hardware`；除 `--readonly`（5 步只读验收）与 `--stress-work <N>` 外，亦支持 `--stress-timeout-ms <MS>`（`1000..=3600000`，默认 `30000`，与 `--readonly` 互斥）调节 AMD `amd_v04` 压测步骤超时。[实机验收步骤](HARDWARE-ACCEPTANCE.md)
