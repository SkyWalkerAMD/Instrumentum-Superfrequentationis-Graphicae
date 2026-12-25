# OC Scanner 操作手册

一次扫描针对一个 PCI 设备。它先保存曲线与锁，实测设备可区分的频率步长，再在四个电压点寻找有余量的频偏，最后测试整条候选曲线。终态报告记录基线恢复是否得到独立回读。查看、导入草稿及对设备发起试用是三个单独的操作。[扫描契约](V03-SCANNER-PLUGINS-SPEC.md#扫描契约)

## 在模拟器上扫描一张卡

最短路径是在装有核心包和 Python 3 的 Linux 主机，从源码根目录执行下面一行。终端会显示量子、四个锚点和置信度，打印的目录中可找到完整的 256 点结果 `scan-result.json`。每次运行使用新的设备状态和套接字。默认模拟模型的预期读回为 10 MHz 量子，节点索引 `2, 76, 150, 225` 的修正偏移分别为 `90, 70, 60, 30 MHz`。[演示脚本](examples/sim-v03.sh)

```sh
bash docs/examples/sim-v03.sh
```

只想检查扫描算法时，核心包中的模拟器也可直接读取本机输入。以下 Linux 命令使用普通账户运行，既不需要服务套接字，也不需要实体卡。输出选取四个 `(节点索引, 修正 MHz)`、量子、独立压力置信度和恢复结果。完整输出还含 `equipment.load_rounds`、累计虚拟负载时间及整条曲线。

```sh
printf '%s\n' '{"mode":"device_model","device":"gpu-a"}' | isg-sim scanner --input /dev/stdin |
    python3 -c 'import json,sys; p=json.load(sys.stdin)["progress"]; print([(a["index"],a["offset_mhz"]) for a in p["anchors"]], p["quantum_mhz"], p["confidence_pct"], p["restored"])'
```

要手动控制扫描，先按使用手册启动隔离模拟器。在同一终端执行下列命令，`democtl` 指向专用的模拟服务，`$gpu` 是刚枚举到的模拟卡。示例将安全限额设为 80 °C、250 W、1.1 V。[启动隔离模拟器](USER-GUIDE.md#启动隔离模拟器)

```sh
democtl --json scan start --device "$gpu" \
    --max-temp-mc 80000 --max-power-mw 250000 --max-voltage-mv 1100 > "$run/start.json"
job=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["job_id"])' "$run/start.json")
democtl --json scan status --device "$gpu" > "$run/status.json"
```

重复最后一行读取同一任务。`phase` 会经过 `measure_quantum`、`probe`、`stress`、`restoring`，以 `completed`、`cancelled`、`aborted` 或 `restore_failed` 结束。`anchor` 从 0 计数。`frequency_mhz` 是 V/F 曲线的读回频率，负载时的核心时钟可另从遥测观察。`null` 表示尚无读数。需要停止正在进行的任务时执行下列请求，然后持续读取状态，核对 `restored`。若恢复读回失败，先处理设备连接或现场恢复。[处置与验收](HARDWARE-ACCEPTANCE.md)

```sh
democtl --json scan cancel --device "$gpu" --job-id "$job"
democtl --json scan status --device "$gpu"
```

只有返回 `phase=completed`、`restored=true` 和候选曲线后，才可选择试用。同一卡的 `job_id` 防止误用上一次结果。下面先提取草稿供规划器预览，再给模拟卡发起有看门狗的事务。可在状态页核对试用的事务和实际设置。此例用 `reset` 主动回退。要保留试用结果，可在到期前以同一事务号执行 `confirm`。[V/F 预览与事务](USER-GUIDE.md#vf-草稿与服务端预览)

```sh
(
set -e
democtl --json scan status --device "$gpu" > "$run/status.json"
python3 - "$run/status.json" "$run/candidate.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    progress = json.load(f)
if progress['phase'] != 'completed' or not progress['restored'] or not progress['curve']:
    sys.exit('A completed scan with verified baseline restoration is required')
with open(sys.argv[2], 'w') as f:
    json.dump(progress['curve'], f)
PY
democtl --json vf preview --device "$gpu" --curve "$run/candidate.json"
tx="scan-trial-$(date +%s)"
democtl --json scan apply-result --device "$gpu" --job-id "$job" --transaction "$tx"
democtl --json status --device "$gpu"
democtl --json reset --device "$gpu"
)
```

试用回执中的 `plan` 列出实际可提交的控制项及拟合误差。默认模拟卡缺少对已配置锁频策略的精确回读，`scan apply-result` 将候选拟合为一个可回退的图形域频偏，并在 `limitations` 说明锁频限制。若扫描前已存在各节点偏移不同的配置，旧 V/F 事务无法用单一域偏移完整恢复它，服务会拒绝该次写入。候选仍可查看或在桌面编辑。

## 四个锚点是怎样得到的

1. 先归零频偏，从首个节点逐次增加 1 MHz 请求。第一次与第二次曲线跳档时的**请求差**给出本设备的量子。分档回读、压力测试结果和瞬时负载时钟分别记录。
2. 低锚点取基准索引加二。高锚点取锁定上界电压降低至少 30 mV 后的最高有效节点。将正索引跨度整除三，取两个中间点，余数留给末段。
3. 每点先测试七个量子的偏移。初试出现计算错误时，回到零偏移重试。已测多个候选后遇到计算错误，从失败的请求减去最近一次实际跨档步长，再退四个量子，最低取零。零档也无法通过、驱动重置、监测失效或触及硬限时进入恢复。
4. 四个锚点之间按**电压**线性插值整数频偏，端点外沿用最近一个锚点的频偏。单候选负载预算至少 5 秒，模拟器推进虚拟负载时间。在候选整条曲线上再运行十轮独立压力测试。置信度为成功轮数除以完成轮数的整数百分比，最高显示 90%。例如 8/10 为 80%，9/10 与 10/10 均为 90%，零轮为未知。`completed` 表示求解和恢复结束，哪怕四个锚点都已求出，整曲线压力测试仍可能得到 0/10。选择是否试用时，应一并核对置信度和自己的负载要求。

黄金向量 `four-anchors-measured-quantum` 使用 13 个教学节点，电压从 700 到 820 mV，间隔 10 mV。请求 10 和 20 MHz 时先后跳档，量子为 10 MHz。第一个锚点最后稳定在 90 MHz，100 MHz 请求失败，修正为 `100 - 10 - 4 × 10 = 50 MHz`。从源码目录执行 `cargo test --locked -p isg-scanner-engine` 可验证引擎，用 `python3 crates/isg-scanner-engine/tests/golden.py` 可独立重算这些黄金向量。日常模拟扫描提供 256 个节点。[黄金向量](discovery/deep/vectors/oc-scanner.json) · [算法依据](discovery/deep/04-oc-scanner-mechanics.md)

| 锚点（协议索引） | 电压 | 最后稳定偏移 | 回退后的偏移 |
|---|---:|---:|---:|
| 0（节点 2） | 720 mV | 90 MHz | 50 MHz |
| 1（节点 4） | 740 mV | 110 MHz | 70 MHz |
| 2（节点 6） | 760 mV | 130 MHz | 90 MHz |
| 3（节点 9） | 790 mV | 150 MHz | 110 MHz |

要在私有模拟设备上换一条非线性稳定边界，在新扫描**之前**运行以下命令，再从 `scan start` 开始。四个输入是各锚点的模拟余量。最终偏移需读取该任务的 `anchors`。

```sh
isg-sim program --socket "$run/device.sock" --device "$gpu" \
    --event '{"event":"scanner_config","model":{"quantum_mhz":10,"anchor_headroom_mhz":[130,110,100,70]}}'
```

## 桌面与保护

从桌面选卡后打开 **OC Scanner**。页内锚点编号为 1–4、曲线节点为 1–256。用 **Start scan** 发起任务，观察电压、曲线读回频率、量子和置信度。**Cancel scan** 请求取消。完成并恢复后，用 **Compare with V/F draft** 与该卡当前草稿比较，**Confirm import** 将 256 点候选载入 V/F 编辑器。只有随后明确执行 **Start watchdog trial** 才进入设置试用。

扫描开始时已有 Safeguard+ 策略，或扫描中首次启用保护时，服务会预存可用的应急功率上限。守护进程重启后发现尚待恢复的扫描，须在同一次系统启动中重新确认原设备的 UUID 和代次。它优先取已记录告警决定与持久保护上限中的较低值。两者均缺时才用预存值，先收紧并读回功率帽，再恢复曲线与锁。正常完成或取消扫描时用不到后备值，已有更低的功率帽会保留。

中断后的恢复成功时，`scan status` 返回 `phase=aborted`、`restored=true`。`reason` 区分三种结果。

| `reason` | 恢复时实际使用的依据 |
|---|---|
| `interrupted_guard_policy_recovered` | 采用扫描时预存的应急上限，并读回确认。旧扫描记录缺少预存值时，可由同卡绑定的保护策略重新算出。 |
| `interrupted_clamp_recovered` | 采用已记录的保护钳位，并读回确认。 |
| `interrupted_recovered` | 恢复原曲线与锁，无需恢复保护功率帽。 |

若仅剩预存的 180 W 上限，恢复时设备的最低可设值已升到 200 W，服务会先把原有的 240 W 降到可设的 200 W，继续等待满足 180 W 的证据。若已读到 170 W，就保留这个更低的值。如果告警发生时已将 200 W 明确记为实际保护决定，则按记录恢复。

恢复写入、持久化或独立读回失败时，`scan status` 会显示 `restore_failed` 和 `recovery_pending`，候选为空，该设备的常规调参继续闭锁。排除故障后，如果设备处于只读维护，管理员可以结束维护并重试恢复。在本页的隔离演示中执行 `democtl profile maintenance --device "$gpu" --enabled false`，再核对扫描状态和实际功率帽。[扫描恢复实现](../crates/isgd/src/scanner.rs)

申请的温、功、压限额与设备允许上限取较低值，达到任一项即中止。Safeguard+ 触发时优先执行应急功率限制，恢复曲线时保留较低功率帽。未确认的试用、维护或恢复、其他控制者冲突、活跃保护及设备身份变化都会影响能否开始或继续扫描。`probe-caps` 在 0.4.0 公共 NVML 后端仍返回 `isg.scanner=unsupported`。该后端缺少经过验证的逐点写入、逐点回读与扫描负载接口（v0.4 新增的独立 GPU 计算压测工作进程不启用实体 GPU 的 OC 扫描）。随包模拟设备返回 `isg.scanner=simulated`，提供可重复的节点读回、负载结果和压力轮次。[保护机制](discovery/deep/05-safeguard-protocol-and-fsm.md) · [实机记录](HARDWARE-ACCEPTANCE.md)
