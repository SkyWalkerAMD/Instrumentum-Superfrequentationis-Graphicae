# RTX 40／50 与数字电源实机验收

每次只签收实际测过的 GPU UUID、PCI 位置、驱动版本、固件、用户权限与连接的 PSU 插口。首轮保存空载基线，并在与其他调参服务协调后开始独占写入。没有硬件的条目标记为待实测。[32 项判定表](discovery/deep/15-revised-linux-feasibility.md)

## 首次枚举与基线

在 GPU 驱动已经工作的 Linux 主机安装 ISG 软件包，按下列顺序记录系统与设备。普通用户即可读取服务信息。

```sh
sudo systemctl start isgd.service
systemctl --no-pager status isgd.service
uname -r
nvidia-smi --query-gpu=uuid,pci.bus_id,name,driver_version,power.limit,power.default_limit,power.min_limit,power.max_limit --format=csv
isgctl --json probe-caps | tee isg-caps.json
isgctl --json status | tee isg-baseline.json
```

从枚举中选取本次测量的 BDF。以下命令把 NVML 给出的八位域规范化，取第一张卡；多卡验收逐个指定已确认的卡。

```sh
bdf=$(nvidia-smi --query-gpu=pci.bus_id --format=csv,noheader -i 0 | tr 'A-F' 'a-f' | sed 's/^0000\([0-9a-f]\{4\}:\)/\1/')
isgctl --json probe-caps --device "$bdf"
isgctl --json watch --device "$bdf" --count 5 | tee isg-watch.jsonl
```

## 写入与恢复

1. 比较 NVML 当前设置、允许范围、步长和 ISG 能力。分别记录图形与显存偏移在指定 P-state 或旧式全域模式的读写支持。遇到权限拒绝或缺少精确回读时保留原始结果，单独记录硬件实际频率。
2. 首次功率测试选择设备允许、低于当前值且可恢复的一个档位。保留基线，应用带时限的试用，先观察配置回读，等待一次超时并核对恢复。重复同一测试后在截止前确认，再按记录的初始值恢复。对图形偏移、显存偏移和锁钟分别测试，一次只变更一个可恢复字段。
3. 风扇测试从设备自动开始，逐扇记录模式、目标、RPM 可见性及来源。接管后正常交还，再在有独立监测条件时验证真实服务的异常退出恢复；登记其他控制器已接管的通道。
4. 数字电源先确认设备身份、固件、插口与 GPU 绑定，独立记录电流与固件告警的采样时刻。用厂商支持的测试设施或模拟回放验证告警。功率保护须回读实际配置限额及驱动执行限额。已有更低上限保持原值。
5. 枚举前后以及一次真实睡眠恢复后比较 UUID／BDF、代次、能力和各源第一条新样本。记录实际 systemd、SELinux 模式和策略拒绝。异常恢复、温度测点及 RPM 由具名硬件或独立仪器验证。

如试用期间屏幕变黑，记录现场观察和同一时段的 Xid、设备失联或到期事件。可从另一终端执行 `sudo isgctl reset --device "$bdf"` 撤回未确认试用。无法操作时，记录到期或下次服务启动后的真实设置回读。

每项记录请求、调用返回、设置回读、独立测量、恢复读数和时间。为每卡保留支持、拒绝、未提供及待测的字段。当前版本以独立模拟器验证 PSU 保护。实体 PSU 还需要该型号的只读 HID 适配器及新鲜逐针测量。在此之前，持卡者可独立签收 GPU 路径。

### 一次可逆的功率试用

在上述基线记录中核对该卡的配置功率帽。让设备所有者选一个处于本卡允许范围、且略低于当前值的 mW 设定。下面的前两次输入分别是基线回读和试验目标，按命令执行顺序写入验收记录。第一次试用故意等待截止，以观测真实回退。

```sh
printf 'Baseline power limit (mW): '; read -r original_mw
printf 'Lower supported limit (mW): '; read -r target_mw
[ "$target_mw" -lt "$original_mw" ] || exit 1
tx="power-timeout-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$tx" --timeout-s 15 --power-mw "$target_mw"
isgctl --json status --device "$bdf"
sleep 17
isgctl --json status --device "$bdf"
nvidia-smi -i "$bdf" --query-gpu=uuid,power.limit,enforced.power.limit --format=csv
```

确认第一轮已回到基线后，第二轮测试确认与主动恢复。每次确认前均核对实际配置回读。若设备报告不支持、拒写、读值未知或回退不完整，记录该结果并结束该项。

```sh
tx="power-confirm-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$tx" --timeout-s 60 --power-mw "$target_mw"
isgctl --json status --device "$bdf"
sudo isgctl --json confirm --device "$bdf" --transaction "$tx"
restore="power-restore-$(date +%s)"
sudo isgctl --json apply --device "$bdf" --transaction "$restore" --timeout-s 60 --power-mw "$original_mw"
isgctl --json status --device "$bdf"
sudo isgctl --json confirm --device "$bdf" --transaction "$restore"
```
