# 遥测插件开发与被动 HID

外部提供者是独立进程。`isgd` 按管理员清单为它建立私有 Unix 套接字，验证进程和设备绑定，接收获准的遥测。协议 v2 只授予 `telemetry` 角色，普通外部测点供显示和录制。Safeguard+ 的设备控制另从受信后端读取已绑定的输入。0.2 的 v1 提供者沿用原会话和消息名。内置模拟设备的读数直接来自设备后端。`plugin list` 列出由清单管理的外部提供者。[v2 契约](V03-SCANNER-PLUGINS-SPEC.md#插件和被动-hid) · [v1 契约](discovery/deep/12-plugin-interface-contract.md)

## 用核心包验证四种合成输入

以下命令无需登录管理员账户、启动守护进程或连接 USB 设备。`isg-sim` 在 stdout 写一份合成 HID JSONL，`isgctl` 从 stdin 解码。每次输出含 `synthetic: true`、时间顺序及各连接器在该时刻的观察值。

```sh
for scenario in normal single-pin-overcurrent six-pin-imbalance disconnect; do
    printf '\n%s\n' "$scenario"
    isg-sim hid-replay --scenario "$scenario" | isgctl --json plugin verify-hid-replay -
done
```

| 场景 | 查看输出中 `events[].connectors[]` 的哪些字段 |
|---|---|
| `normal` | 最后一次 `currents_ma` 中，插口 1 的最高针 12,000 mA、极差 5,500 mA，均恰好等于阈值，`software_alarm=false`。`firmware_alarm` 有自己的采集时间。 |
| `single-pin-overcurrent` | 插口 1 第 1 针为 12,001 mA，其余为 10,000 mA，该插口的 `software_alarm=true`。 |
| `six-pin-imbalance` | 插口 1 最大 9,501 mA、最小 4,000 mA，极差 5,501 mA 触发 `software_alarm`。插口 2 单独计算。 |
| `disconnect` | 在 `events[]` 中找到 `connected: false`。最后已知电流和固件告警时间保留，`currents_stale` 与 `firmware_stale` 变为真。 |

要用文件重复检验，可执行 `isg-sim hid-replay --scenario disconnect --output disconnect.jsonl`，再执行 `isgctl --json plugin verify-hid-replay disconnect.jsonl`。软件判据为任一有效针**严格超过** 12,000 mA，或同插口有效针最大值减最小值**严格超过** 5,500 mA。等于阈值时该项比较为假。六针全缺为未知。固件告警只取固件输入报告。读取任一类数据都只更新该类的时间，1,000 ms 到期即标为陈旧。[合成场景文件](../crates/isg-sim/fixtures/hid) · [解码器与判据](../crates/isg-plugin-sdk/src/hid.rs)

HID JSONL 每行版本为 1，文件含 1–4,096 条按时间排序的记录，每行最多 1,024 字节。`kind=input` 行含 `synthetic`、`at_mono_ns`、`connector`、`input_kind` 和原始 `report`。电流报告的前三字节为类型 1、插口号 1 或 2、六个有效位。后面六组小端 `u16` 表示 mA，未设有效位的槽填零。固件报告是 `[2, 插口号, 0或1]`。`disconnect` 行只有版本、来源和时间。这两行是可直接交给验证器的完整输入，先上报插口 1 的固件告警，再断连。

```sh
isgctl --json plugin verify-hid-replay - <<'JSONL'
{"version":1,"synthetic":true,"at_mono_ns":100000000,"kind":"input","connector":1,"input_kind":"firmware_alarm","report":[2,1,1]}
{"version":1,"synthetic":true,"at_mono_ns":200000000,"kind":"disconnect"}
JSONL
```

## 实现一个 v2 提供者

Rust SDK 入口为 `isg_plugin_sdk::serve_provider(socket, provider, host, &mut backend).await`。`HostCredentials` 指定宿主 UID、GID 和可选 PID。实现 `TelemetryProvider` 的 `sources()` 提供固定的 `SourceDescriptor` 列表，`poll(ids, now_mono_ns)` 为每个已请求 ID 返回一条 `PluginSampleV2`。`revision()` 和 `healthy()` 可随目录和输入状态更新。回调应读取有界缓存或非阻塞输入。需要耗时采样的适配器应将采集与响应解耦。[SDK 接口](../crates/isg-plugin-sdk/src/provider.rs) · [参考提供者](../crates/isg-plugin-sdk/src/bridge.rs) · [协议类型](../crates/isg-protocol/src/v03.rs)

为新解码器准备测试时，可以在依赖 `isg-plugin-sdk` 和 `serde_json` 的 Rust 工具中生成两行输入。下面的程序写出插口 1 的单针过流和稍后的断连，stdout 可直接接到 `isgctl --json plugin verify-hid-replay -`。参考桥的 `hid_sources("lab-psu")` 可生成完整的 16 项源目录。[SDK 导出项](../crates/isg-plugin-sdk/src/lib.rs)

```rust
use isg_plugin_sdk::{HidInput, HidRecord};
use std::io::{self, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut milliamps = [Some(10_000); 6];
    milliamps[0] = Some(12_001);
    let pins = HidInput::Currents { connector: 1, milliamps };
    let records = [HidRecord::input(100_000_000, &pins)?, HidRecord::disconnect(200_000_000)];
    let mut out = io::stdout().lock();
    for record in records {
        serde_json::to_writer(&mut out, &record)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}
```

在 Linux 源码目录执行 `cargo test --locked -p isg-plugin-sdk`，可测试真实 Unix 套接字的对端凭证、握手、分页、重连时效及只读帧解码。协议中的时间和来源字段均由 SDK 与宿主两端校验。

| 宿主请求 | 提供者响应 |
|---|---|
| `plugin.hello` | 核对 `provider`、`provider_epoch`、版本和角色。回显会话、选定版本 2 和 `telemetry`。握手预算 2 秒。 |
| `plugin.sources` | 按 `offset` 返回同一 `revision` 的目录。一页最多 32 项，最多 256 项。末页 `next=null`。每页 1 秒。 |
| `plugin.poll` | 按目录版本和 1–32 个互异的登记 ID，逐项返回 `id`、`provider`、`status`、`value`、`sample_seq`、`collected_at_mono_ns`、`time_basis`、`ttl_ms`、`stale`。期限 1 秒。 |
| `plugin.health` | 回显同一 `provider_epoch` 和 `alive`。心跳只反映连接状况。期限 1 秒。 |

线上消息为 JSON-RPC 2.0。每帧是四字节大端长度加 UTF-8 JSON，最大 65,536 字节。Linux 宿主以 `SO_PEERCRED` 核对固定的 UID、GID 与 systemd 实际启动的 PID。参考提供者会核对宿主凭证。源 ID、设备、通道、指标、单位及取值范围都受管理员清单约束。目录全页收齐才更新。错误、超时和重连独立按提供者处理。[宿主目录校验](../crates/isg-telemetry-bus/src/plugin/catalog.rs)

同一来源以 Linux `CLOCK_BOOTTIME` 的采集时间和样本序号计龄。实际读取可用 `direct_read`，能映射到同域的上游采样可用 `source_sample`。时间未知用 `unknown`，采集时刻填 `null` 并标 `stale`。实际 TTL 取清单与源声明的短者。断连、失败、时钟无法验证或年龄达到 TTL 时，旧测量不能作为新的控制输入。重复回复及心跳都不会使数据变新。HID 离线分析以文件自带的合成时钟定位。把同一文件作为在线插件输入时，归档时间无法映射到当前启动时钟，线上读数标为陈旧。[逐源时序](discovery/deep/11-telemetry-scheduler-and-bus.md)

## 在 systemd 上注册参考回放提供者

下面的 Linux 示例使用已安装的 0.3.0 核心包、系统 `isgd.service`、专用本地用户与组 `isg-labpsu`、合成设备名 `lab-psu`。先建立无登录 shell 的专用系统账户及同名主组，确认它没有额外组且该组只有它使用。包内 `/usr/libexec/isg/plugins/isgctl` 负责运行受监管的提供者。把示例从项目源码目录安装到对应位置。

```sh
sudo groupadd --system isg-labpsu
sudo useradd --system --gid isg-labpsu --no-create-home --shell /sbin/nologin isg-labpsu
```

如果账户已由站点配置建立，先用 `id isg-labpsu` 核对后从这里继续。

```sh
work=$(mktemp -d)
isg-sim hid-replay --scenario normal --output "$work/normal.jsonl"
python3 docs/examples/labpsu-manifest.py > "$work/labpsu.json"
sudo install -d -m 0755 /etc/isg/plugins /etc/isg/plugin-input
sudo install -d -o root -g isg-labpsu -m 0750 /etc/isg/plugin-input/labpsu
sudo install -o root -g isg-labpsu -m 0640 "$work/normal.jsonl" /etc/isg/plugin-input/labpsu/
sudo install -o root -g root -m 0644 "$work/labpsu.json" /etc/isg/plugins/
sudo install -o root -g root -m 0644 docs/examples/isg-plugin-labpsu.service /etc/systemd/system/
```

清单生成器读取本机实际专用 UID／GID，允许 `c1`、`c2` 各六针电流（单位 `A`，最短周期 100 ms）及各自的软件／固件告警（`bool`）。启用 `protocol_version: 2` 与 `auto_start: false` 后，管理员可显式激活该 ID。此回放清单省略 `hidraw_index`，单元使用 `--replay`、`PrivateDevices=yes` 与 `DevicePolicy=closed`。`DeviceAllow` 保持空列表，挂载仅包含批准的程序与套接字。只读合成 JSONL 无需 HID 的 udev 规则、sysfs 绑定或实体单元专用的系统调用过滤。普通账户直接运行本页开头的离线验证命令时，也无需安装这个单元。[清单生成器](examples/labpsu-manifest.py) · [合成回放单元](examples/isg-plugin-labpsu.service)

在 `systemctl edit isgd.service` 中为**现有**启动命令追加 `--plugin-manifest /etc/isg/plugins/labpsu.json`。下例适用随包默认 `ExecStart` 和模拟器 drop-in（`$ISG_BACKEND_ARGS` 由 systemd 展开）。已有站点参数也应保留。

```ini
[Service]
ExecStart=
ExecStart=/usr/sbin/isgd $ISG_BACKEND_ARGS --plugin-manifest /etc/isg/plugins/labpsu.json
```

在无卡的专用测试主机上，也可让系统服务使用随包模拟设备。先停止 `isgd`，使原后端完成恢复，然后安装模拟器 drop-in。下一步启动时，systemd 会同时拉起 `isg-sim.service`。手工启动的私有演示服务使用自己的套接字。[模拟后端单元配置](../packaging/systemd/sim.conf)

```sh
sudo systemctl stop isgd.service
sudo install -d /etc/systemd/system/isgd.service.d
sudo install -m 0644 /usr/share/isg/sim.conf /etc/systemd/system/isgd.service.d/50-sim.conf
```

在启用 SELinux 的 EL 系统先恢复包策略定义的标签。结束当前设置试用后，重载单元并重启守护进程，让它读取新增清单。使用 root 或 `isg-admin` 账户执行 `register` 以激活事先批准的 `labpsu`。`list` 和 `status` 可由监控身份读取。收到回执后用 `status` 查看握手及首轮采样结果。[EL 插件策略](../packaging/rpm/README.md)

```sh
if command -v selinuxenabled >/dev/null && selinuxenabled; then
    sudo restorecon -R /etc/isg /etc/systemd/system/isg-plugin-labpsu.service /usr/libexec/isg/plugins/isgctl
fi
sudo systemctl daemon-reload
sudo systemctl restart isgd.service
isgctl --socket /run/isg/isgd.sock --json plugin list
isgctl --socket /run/isg/isgd.sock --json plugin register --provider labpsu
isgctl --socket /run/isg/isgd.sock --json plugin status --provider labpsu
```

在桌面 **Plugins** 中选择提供者，可以分别查看 `online`、采样延迟、源数量和 `stale`。连接正常的回放插件也可能只有陈旧测量。提供者没有注册成功时，先核对清单路径、单元实际参数、固定 UID／GID、可执行文件与套接字的只读绑定，再查看 `journalctl -u isgd.service -u isg-plugin-labpsu.service -b`。

## 实体 HID 的接入条件

参考桥接支持项目自定义的 **`isg-passive-v1` 输入描述符**。先将实物与提供者绑定。管理员在清单顶层指定 `hidraw_index=N`（0–255）。提供者用 `--hid-binding FILE` 读取独立的绑定文件，内含 `device`、`decoder`、同一 `hidraw_index`、字符设备 `major`／`minor` 及 `hid_id`、`hid_phys`、`hid_uniq`。文件由 root 管理，身份与描述符须与现场读取吻合。站点的早期 udev 规则先匹配已指定的物理设备，设置专用 `GROUP` 与 `ENV{ISG_PASSIVE_HID}="1"`。随包规则随后设为 `0440`，EL 上赋予 `isg_plugin_hid_device_t`。设备重枚举后应复核身份和绑定。[udev 规则](../packaging/udev/70-isg.rules) · [Linux 只读实现](../crates/isg-plugin-sdk/src/linux.rs)

假设现场已确认的节点为 `/dev/hidraw2`、清单中的 `hidraw_index` 为 2、绑定文件为 `/etc/isg/plugin-input/labpsu/device.json`。用 `sudo systemctl edit isg-plugin-labpsu.service` 将以下实体专用 drop-in 加到上述参考单元，保留专用用户、私有设备视图和原有的套接字、可执行文件挂载。部署其他已确认节点时，清单、绑定文件和所有设备路径都须使用实际编号。合成回放单元省略此 drop-in。

```ini
[Service]
ExecStart=
ExecStart=/usr/libexec/isg/plugins/isgctl --socket /run/isg/plugin-labpsu/provider.sock plugin serve --provider labpsu --device lab-psu --hid-binding /etc/isg/plugin-input/labpsu/device.json
DevicePolicy=closed
DeviceAllow=/dev/hidraw2 r
BindReadOnlyPaths=/dev/hidraw2
BindReadOnlyPaths=/sys/class/hidraw/hidraw2/device/uevent:/run/isg/plugin-labpsu/hid-identity
BindReadOnlyPaths=/sys/class/hidraw/hidraw2/device/report_descriptor:/run/isg/plugin-labpsu/hid-descriptor
SystemCallArchitectures=native
SystemCallFilter=~ioctl
SystemCallErrorNumber=EPERM
```

设备策略可用 `closed` 或 `strict`，只放行指定节点的读权限。节点与两份 sysfs 属性都使用强制只读绑定。Ubuntu 与 EL 同时使用内核系统调用过滤，将提供者限制为本机架构并拒绝 `ioctl`。EL 的 SELinux 权限也继续生效。保存站点 drop-in 并执行 `sudo systemctl daemon-reload` 后，可以在激活前查看 PID 1 已加载的属性。

```sh
systemctl show isg-plugin-labpsu.service \
    -p DevicePolicy -p DeviceAllow -p BindReadOnlyPaths \
    -p SystemCallArchitectures -p SystemCallFilter -p SystemCallErrorNumber
```

如果从前面的回放配置切换，请结束未确认的设备试用，再按上节的步骤重启 `isgd`，让它读入带 `hidraw_index` 的清单。`auto_start: false` 的提供者仍通过 `isgctl --socket /run/isg/isgd.sock plugin register --provider labpsu` 激活，在同一服务的 `plugin status` 中核对结果。

`isgd` 在启动前和启动后通过系统服务总线读取 PID 1 的有效单元属性。在 `org.freedesktop.systemd1.Service` 上，`SystemCallFilter` 的首项须为 `false`（拒绝列表），名称列表中须含独立条目 `ioctl`。`SystemCallArchitectures` 只能含 `native`。本例使用全局 `SystemCallErrorNumber=EPERM`。启动后守护进程还要核对已绑定的 `MainPID` 的 `/proc/PID/status`，须见 `NoNewPrivs: 1` 和 `Seccomp: 2`。缺少必要约束或无法验证时，守护进程拒绝建立实体提供者会话。Linux 开发者可在源码目录执行 `cargo test --locked -p isgd provider_unit_exact_read_only_mounts`，无需设备即可核对宿主对回放授权、物理绑定与过滤属性的判定。[守护进程单元检查与测试](../crates/isgd/src/plugins/unit.rs)

参考桥只以只读、非阻塞方式接收自发输入报告。依赖输出报告、Feature 请求或厂商握手的型号会缺少可用被动数据。确认某款实物前，还需核实现场固件、插口归属、采集时刻与独立测量。本版没有实体数字电源验证记录。[实机验收](HARDWARE-ACCEPTANCE.md)
