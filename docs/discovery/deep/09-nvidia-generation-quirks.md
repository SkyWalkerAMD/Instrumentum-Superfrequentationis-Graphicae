# 09 · NVIDIA 显存时钟、电压模式与温度来源

Afterburner 4.6.7 Beta 2 按当前显卡返回的能力选择控制路径。界面的显存频偏用 MHz，设备请求使用另一层单位，每针数据率又有自己的口径。温度也要记录提供者和测点。本次离线复核了程序的换算、分支和筛选行为，具体板卡实例来自下列厂商资料或署名测试。

## 显存的显示、请求与数据率

**Verified by REA。** 主界面先探测绝对显存时钟控制，缺少该能力时再探测有符号频偏。两种输入都将界面的整数 MHz 乘以 1,000，并按所选模式的范围夹取。硬件监控源把后端时钟除以 1,000 显示为 MHz。随包控制 SDK 也把显存时钟和频偏标为 kHz。NVIDIA 的公开时钟查询为每个时钟域分别提供存在标志和 kHz 值。[NVIDIA 时钟接口](https://docs.nvidia.com/nvapi/group__gpuclock.html)

读取当前显存时钟时，后端会先复用缓存。需要重新查询时，关闭 PLL 时钟监控（发行配置的默认值）且具备普通频率查询能力，才按所选时钟类型读取。打开 PLL 监控时使用另一种时钟查询。两种查询均使用第二版格式。成功后，包装器将调用方需要的时钟域原值写回，显存域在此层没有额外倍率。普通频率路径写回前也未逐域复查存在标志。选中的查询失败时，包装器直接报告失败。上一层读取当前时钟的流程此时可再尝试性能时钟查询。

写入显存频偏时，性能状态分支将有符号频偏原值送入第一版的单域请求，驱动返回成功状态时，该设置入口才报告成功。V/F 分支先取得有效区间，再将显存频偏原值送入显存区间，核心频偏则使用独立的核心倍率。该后端的成组设置未向上返回单域写入的成功标志。主程序随后分别回读可用域的偏移。以范围内的 **+125 MHz** 为合成示例，性能状态请求中的显存频偏是 **+125,000 kHz**。回读偏移可核对设定值，核对硬件实际运行频率还需读取当前时钟。[控制提交与回读](../04-oc-control-pipeline.md) · [V/F 曲线单位](../03-vf-curve-mechanics.md)

图表还能应用用户配置的校正公式。随包发行说明以乘二展示有效显存速率为例。该公式作用于监控读数，界面写入显存频偏有自己的换算路径。对照不同软件时，应先确认所比较的是时钟域读数、频偏，还是每针数据率（Gb/s）。

| 架构与实例 | 厂商或测试报告中的换算 | 适用范围 |
|---|---|---|
| Turing · RTX 2080，GDDR6 | MSI 把其规格页面上的 7,000 MHz 对应到 14 Gb/s 每针，即按该页面口径乘二。 | 这是产品规格的显示例。该 FAQ 没有测 Afterburner 的频偏写入。[MSI 的 RTX 2080 说明](https://www.msi.com/faq/3268) |
| Ampere · MSI RTX 3080 SUPRIM X，GDDR6X | 评测使用 Afterburner 4.6.3 Beta 4，显存频偏 +1,000 MHz 时报道的数据率由 19 升至 21 Gb/s。 | 属于这块板的测例。同代 RTX 3060 Ti 有 GDDR6 和 GDDR6X 版本。[RTX 3080 测试](https://www.thefpsreview.com/2021/01/08/msi-geforce-rtx-3080-suprim-x-video-card-review/3/) · [NVIDIA RTX 30 规格](https://www.nvidia.com/en-us/geforce/graphics-cards/30-series/) |
| Ada Lovelace · RTX 4070 Founders Edition，GDDR6X | 评测的显存频偏 +1,000 MHz 对应 21 至 23 Gb/s。 | NVIDIA 还列出 GDDR6 版 RTX 4070。记录中需保留显存类型。[RTX 4070 FE 测试](https://www.thefpsreview.com/2023/04/19/overclocking-nvidia-geforce-rtx-4070-founders-edition/) · [NVIDIA RTX 4070 规格](https://www.nvidia.com/en-us/geforce/graphics-cards/40-series/rtx-4070-family/) |
| Blackwell · ASUS Prime RTX 5070，GDDR7 | 评测将 Afterburner 频偏调高 2,000 MHz，GPU-Z／HWiNFO 的显存时钟从 1,750 升至 2,000 MHz，每针速率从 28 升至 32 Gb/s。就这次变化而言，时钟增量是滑块增量的八分之一，数据率增量按 Mb/s 计是其两倍。 | 随包 4.6.6 发行说明记有 RTX 50 的 +3,000 MHz 范围扩展，实际可用范围和达成值要逐卡确认。RTX 5050 首发桌面版使用 GDDR6，笔记本版使用 GDDR7。[RTX 5070 测试](https://www.hwcooling.net/en/tweaking-geforce-rtx-5070-overclocking-undervolt-and-cooling/4/) · [NVIDIA RTX 5050 首发规格](https://www.nvidia.com/en-my/geforce/news/rtx-5050-desktop-gpu-and-laptops/) |

## GPU 电压的三种控制语义

| 能力分支 | 程序行为（Verified by REA） | 如何解释读数 |
|---|---|---|
| 绝对核心电压 | 界面独立探测绝对电压设置能力。在观察到的 NVIDIA 性能状态分支，绝对值随所选设备的性能状态请求提交。 | 控制目标使用 mV。当前核心电压有独立的监控读取，图表将 mV 除以 1,000 显示为 V。 |
| 有符号电压偏移 | 未使用 V/F 路径时，后端使用性能状态的核心电压偏移读写接口，界面单位为 mV。 | 偏移、当前实测电压和 V/F 曲线节点的电压坐标有不同含义。可以分别读到哪些量取决于板卡能力。 |
| 相对电压调节 | 使用 V/F 路径时还要探测电压轨调节是否可用。成功时，界面单位为 %。此分支给出的默认值及下限为 0，上限为 100，当前设定另向电压轨读取。 | 百分比表示该控制项的位置。将 50% 换成特定 mV，或据此预测实时核心电压，都需要驱动与板卡的标定。 |

**Inferred from config/strings/imports。** 随包配置默认关闭电压控制解锁及电压监控解锁。随包帮助所列的 Reference design、Standard MSI、Extended MSI、Third party 用于选择可识别的板卡／稳压器范围，Extended MSI 仅对部分型号扩展范围。选择其中一项后，控制仍受上述能力探测约束。

随包发行说明给出了板级边界。Turing 时期分别列出参考设计 RTX 20 与拥有多路可调电压的 MSI RTX 2080 Ti Lightning。Ampere 时期先列出参考设计 RTX 30，随后为特定 RTX 3060 Ti 修订增加电压支持。Ada 的低成本硬件修订也另获支持。Blackwell 的 4.6.6 记录说明，当时的参考板受显示驱动限制，扩展的多路调压无法使用。4.6.7 才单列 MSI RTX 5090 Lightning。将板卡列入支持范围，也不能单独证明其每条电压轨都可读、可写或有某个电压上限。[硬件能力与板级实现](../08-ring0-dependency-surface.md)

## 热点、显存结温与逐颗温度

**Verified by REA。** NVIDIA 原生温度路径按所选 GPU 请求传感器列表，保留 GPU、显存和板卡三种目标，每种目标在这条路径中各有一个输出。同目标有多条时，后遍历的值覆盖先前值。主程序另按 GPU、PCB、显存和 VRM 四类分别探测最多五个候选索引。候选序号本身缺少物理测点信息。当前样本中，从这条原生路径到具名 GPU 热点、显存结温或各颗显存的对应关系均待证。[NVIDIA 温度接口](https://docs.nvidia.com/nvapi/group__gputhermal.html) · [原生温度来源与缺值](../07-telemetry-and-mahm.md)

| 温度指标 | 有出处的覆盖 | 在 Afterburner 中的归属 |
|---|---|---|
| GPU Hot Spot | 外部测试用 HWiNFO64 Pro 在 Palit RTX 4090 GameRock OC 上分别记录了 GPU 温度、GPU 热点和显存结温。HWiNFO 8.52 于 2026 年 8 月另行公布 Blackwell 热点支持。 | 有提供者明确命名热点时才可标为该项。额外的原生 GPU 温度通道保留其原始名称。[RTX 4090 测试](https://ascii.jp/elem/000/004/108/4108601/5/) · [HWiNFO 8.52 发布记录](https://hwinfo.com/forum/threads/hwinfo-v8-52-released.11310/) |
| 显存结温 | HWiNFO 6.42 已公布对 RTX 30 系列 GDDR6X 显存结温的监测。上述 RTX 4090 板卡测试也记录了具名结温。 | 普通显存目标只证明温度来自显存域。将具名结温作为单独读数保存，保留来源及单位。[HWiNFO 6.42 发布记录](https://www.hwinfo.com/forum/threads/hwinfo-v6-42-released.7016/) · [RTX 4090 的传感器区分](https://ascii.jp/elem/000/004/108/4108601/5/) |
| GDDR6X／GDDR7 逐颗温度 | HWiNFO 8.52 公布了 NVIDIA GDDR6X／GDDR7 逐颗温度功能。其作者还给出了若干板型的颗粒位置图，包括 RTX 5080、5090。 | 按外部读数标识逐项建源，保留 GPU 实例与颗粒编号。颗数和物理位置需对应具体板型。单一显存温度无法还原每颗的值。[HWiNFO 8.52 发布记录](https://hwinfo.com/forum/threads/hwinfo-v8-52-released.11310/) · [HWiNFO 板型位置图](https://www.hwinfo.com/forum/threads/nvidia-gpu-memory-chip-maps.11285/) |

随包 HWiNFO 插件从外部共享数据中按传感器实例、读数类型和名称匹配，名称忽略大小写。实例通配会接受多个实例，区分多 GPU 时需要明确关联。映射打不开或无法建立视图时，插件使缓存读数失效。随包示例配置没有预设上述热点或逐颗显存源。跨过这条输入链仍需外部提供者实际导出目标、启用插件并配置匹配项。原生读数在 GPU 暂不可访问时还可能返回零，应保留设备状态。[外部监控及缓存](../07-telemetry-and-mahm.md)

本轮项目现场实测覆盖为零张显卡。函数证据可复核单位、能力分支和数据来源。每个 SKU／VBIOS／驱动组合实际接受的频偏、百分比电压与 mV 的对应关系、实装显存颗数和传感器位置，仍需同一卡上的回读或独立测量。
