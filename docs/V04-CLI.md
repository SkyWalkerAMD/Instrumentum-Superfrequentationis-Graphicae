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
isgctl --sim telemetry gpu
```

在运行下面的模拟压力测试前，确认 `whoami` 的 `sim_mode` 和 `can_write` 都为 `true`。遥测和压力测试命令带上 `--sim` 后只接受模拟服务，省略时使用所连接服务的实际模式。遥测的文本标题和 JSON 的 `simulated` 字段都标明模式。读取遥测、查询任务状态只需读权限，启动、取消任务则沿用控制服务现有的写授权，模拟模式也一样。

不带 `--device` 时列出全部 GPU。若多卡遥测超过单个回复的 64 KiB 上限，CLI 会在同一连接上获取设备清单，再按 PCI 地址逐卡读取。全部设备身份和模式核对成功后才输出结果。各条读数保留自己的采样时间。下例从模拟设备列表中选取第一块 NVIDIA 卡的完整 PCI 地址（BDF），再读取该卡。

```sh
gpu=$(isgctl --sim --json telemetry gpu | python3 -c '
import json, sys
cards = json.load(sys.stdin)["devices"]
print(next(d["binding"]["bdf"] for d in cards if d["binding"]["vendor"] == "nvidia"))')
isgctl --sim --json telemetry gpu --device "$gpu"
```

每个 `devices[]` 条目都有提供者 `provider`，以及由 `vendor`、`bdf`、可选的 `uuid` 和服务分配的设备代次 `generation` 组成的设备身份。成功枚举但没有可见 GPU 时，`devices` 为空。若用 `--device` 指定的 BDF 已经消失，服务会返回设备丢失错误（`-32005`）。每条读数用 `key` 中的 `provider`、`device_id`、`channel_id`、`metric`、`unit` 标识。同一卡上可以同时有正常和不可用的读数，请逐条看 `status`。状态为 `ok` 且 `value` 为 `0` 表示测得零值，`value` 为 `null` 表示没有数值，表格中显示为 `-`。采样时间及其依据见 `collected_at_mono_ns`、`time_basis`，有效期见 `ttl_ns`。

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

CLI 退出码为 0 表示本次请求收到有效响应。`termination_reason` 为 `null` 表示任务尚未结束，此时 `passed` 为 `false`。在 Vulkan 上，工作进程等待 fence 完成，读回结果并逐个与 CPU 独立计算的参考值比对。`completed_work` 统计已比对的 `u32` 数量，`data_errors` 统计其中的不匹配数。只有终止原因为 `completed`、`completed_work` 达到正数 `expected_min_work` 且 `data_errors` 为零，`passed` 才为 `true`。`cancelled`、`timed_out`、`data_mismatch` 等终态也会保留已比对的数据量。

## 判读带宽和硬件结果

| 负载 | JSON 字段 | Vulkan 工作进程的测量依据 |
| --- | --- | --- |
| `vram` | `vram_gib_s`（GiB/s） | 每个已比对的字计 4 字节读和 4 字节写。以 GPU 在计算派发前后记录的时间戳计时，字节数除以秒数再除以 2³⁰。 |
| `interconnect` | `interconnect_gb_s`（十进制 GB/s） | 每个已比对的字计 4 字节上传和 4 字节下载。主机从提交开始计时，直到 fence 完成并对读回缓冲区执行缓存失效处理。字节数除以往返秒数再除以 10⁹。 |

`measurement` 给出 `bytes`、各批次计时合计 `elapsed_ns`，以及 `time_basis`（`device_timestamp` 或 `host_round_trip`）。另一种负载的带宽字段为 `null`，有效计时缺失时对应的带宽也为 `null`。模拟任务标为 `simulated: true`、`backend: "simulator"`，`measurement` 和两种带宽都为 `null`。

实机验收需要目标显卡、配套驱动与 Vulkan ICD，以及工作进程可访问的渲染节点。在该卡上实际运行后，核对设备身份、`simulated: false`、`backend: "vulkan_hardware"` 和最终判定。单独的软件 Vulkan 自检验证软件 ICD 上的计算与读回。[工作进程配置与验证](V04-PACKAGING.md)

原有的可逆试用验收命令仍须选择一种模式。模拟验收用 `isgctl accept --sim` 或 `isgctl accept --mode sim`，实机验收用 `isgctl accept --hardware` 或 `isgctl accept --mode hardware`。[实机验收步骤](HARDWARE-ACCEPTANCE.md)
