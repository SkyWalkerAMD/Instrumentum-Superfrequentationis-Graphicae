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

桌面的配置页可给槽位命名，例如 `demo`，用 `Capture current settings` 读取当前设置并保存。对应的 CLI 操作如下。导出文件包含版本、名称、BDF、UUID 和设置列表；导入后仍须单独试用。开机槽位由 `profile set-startup --device BDF --name NAME` 选择，`--clear` 清除选择。

```sh
democtl --json profile list --device "$gpu"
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

## 桌面操作

启动选项为 `isg-gui [--socket PATH] [--readonly] [--theme system|dark|light]`。切卡时以 BDF、UUID 和设备代次核对草稿。断线重连会重新获取身份、设备和样本，未确认的写入结果可从当前状态与设备回读中查证。

1. **主控台**。核对顶部选卡、连接角色和模拟标志。频偏以 MHz 显示，功率和温度以对应控件的单位显示。仅对当前设备可用的字段建立草稿。联动功率／温度及其优先级属于编辑规则。试用后观察配置回读和倒计时，确认只对当前待决事务生效。到期由服务端执行回退，关闭窗口不影响看门狗。
2. **V/F 编辑器**。横轴为电压 mV，纵轴为频率 MHz。点击或拖动节点，Shift 点击选区间，Shift 拖动框选。拖动选中的节点可相对移动整个选区，`Flatten` 把选区拉平到活动节点的目标频率。滚轮缩放、右键拖动平移、`Fit` 恢复全图。按 L 切换活动点的锁帽，先比较实线目标、虚线规划线、最大误差与 RMS，再决定是否试用。对于缺少精确回读的锁帽，本次试用需要操作者明确接受驱动回执和默认复位方式。
3. **风扇编辑器**。先选实际通道，再增删或拖动温度／占空比节点。比较 `Linear`、`Step` 及冷却迟滞，设置刷新间隔、强制刷新与零需求时交回自动。提交前检查设备允许的手动范围。观察“固件自动”“服务持有”“外部手动”及无法回读的状态，需要释放时使用 `Return to firmware`。
4. **供电保护**。按接头区分六路电流、固件告警和软件阈值。分别核对接头绑定、当前数据时效、默认功率、设备下限、已配置功率及保护上限。`Acknowledge events` 登记已读状态。
5. **配置槽位**。选择当前设备的槽位，在指定路径导入或导出 JSON。先检查 BDF、UUID、设置字段，再保存，随后试用并确认。开机槽位、启动抑制与维护模式由服务返回。配置导入文件与 V/F 草稿文件使用不同结构。
6. **模拟面板**。连接到 `isgd --sim` 时可见。管理员可选上表中的场景，监控用户可观察其结果。

| 快捷键 | 用途 |
|---|---|
| Ctrl+F | 打开 V/F 视图 |
| Ctrl+Enter | 提交当前视图可应用的草稿 |
| Ctrl+R | 请求复位或回滚所选 GPU |
| L | 在 V/F 编辑器切换活动点锁定 |

## 从界面状态定位问题

| 看到的状态 | 核对方法 |
|---|---|
| 套接字连接失败 | 确认客户端和守护进程使用相同的 `--socket`。系统服务可用 `systemctl status isgd.service` 和 `journalctl -u isgd.service -b` 检查本次启动。隔离演示的日志在 `$run/daemon.log` 和 `$run/sim.log`。 |
| 已连接但写控件不可用 | 在同一桌面用户会话执行 `isgctl --json whoami`，自定义套接字需加相同的 `--socket`。核对组是否已随新登录生效、GUI 是否设置 `--readonly`，再查看选卡能力、维护状态和未决事务。 |
| 读数缺失或变为 stale | 在 `status` 或逐帧 `watch --json` 中核对同一流键的提供者、采集时间与 TTL。连接中断时先恢复服务，再等待该源产生新样本。 |
| 窗口未能打开 | 从普通用户已登录的桌面终端启动 `isg-gui`，查看错误输出，核对 X11 或 Wayland 会话和 GL 驱动。SSH 无头会话仍可用 `isgctl`。 |
| 断线后不确定试用是否成功 | 重新连接并核对同一 BDF、UUID、事务号、剩余时间及配置回读，确认当前状态后再决定是否提交新操作。 |

## 维护与验收

`isgctl completions bash`、`isgctl completions zsh`、`isgctl completions fish` 将补全脚本写到标准输出，可按各自 shell 的方式加载。现有自动化可继续使用原有 `--json` 命令和默认 `watch` 的逐行格式。

模拟演示结束后关闭窗口，在原终端执行 `stop_demo`。先退出守护进程使其完成恢复，再停止虚拟设备。`$run` 内保留日志、曲线与状态供核对，确认无需留档后可删除该临时目录。

开发者可以在没有显示服务器时运行 `cargo test --locked -p isg-gui --test gui_interactions`。Linux 实窗验收从普通账户运行 `bash tests/run-gui-e2e.sh RELEASE_DIRECTORY`，使用 Xvfb、Mesa llvmpipe 和独立的 `isgd --sim`。`isg-gui --socket PATH --smoke-frames 60` 会在真实窗口渲染后输出 JSON，可核对 renderer、帧数、像素尺寸、连接、BDF、UUID 和角色。

| 验收环境 | 覆盖范围 |
|---|---|
| Rocky 8 原生用户态、Nehalem-v1 完整客体 | 预取锁定依赖后断网编译，检查四个 ELF 的加载器、GLIBC 符号上限和 CPU 基线，在真实 v2 指令集条件下执行程序。 |
| Ubuntu 22.04、24.04、26.04 完整 VM | 每版构建核心／桌面 DEB，安装对应的原版 0.1.0 核心包，再升级、安装桌面、验收 systemd 及卸载。 |
| Rocky 8、9、10 官方容器 | 对同一套 EL8 RPM 做软件包安装、0.1.0 升级和卸载检查。 |
| UBI 8、9、10 公开容器 | 核心升级、已安装程序和策略注册必须通过。桌面 RPM 核对元数据及内容，查询当前公开仓能否解析所需能力。遇到缺少 `libxkbcommon-x11.so.0()(64bit)` 等依赖时记录受限项。完整桌面另在具备依赖的发行版验收。 |
| 已注册的完整 RHEL 8、9、10 | 手动工作流选择 `full_rhel`，在启用 SELinux Enforcing 的可丢弃主机检查安装、服务域、模拟服务及卸载。 |

工作流在 main 上也汇总两份 RPM、六份 DEB、一份源码和 `SHA256SUMS`，供检查测试过的文件。推送与工作区版本相符的版本标签后，只有测试与资产校验均通过才创建 GitHub Release。上述软件测试和实际硬件分别记录。[CI 工作流](../.github/workflows/linux.yml) · [硬件验收表](HARDWARE-ACCEPTANCE.md)
