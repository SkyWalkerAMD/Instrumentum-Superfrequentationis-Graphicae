# ISG 0.3 插件、扫描保护与桌面通知安全审计

**四套发行版的本地实包安全验收通过。** Rocky 8.10 的完整装卸窗口出现 10 条系统 D-Bus 策略重载通知，每条均对应一次成功的内核策略载入。其余 AVC 或 USER_AVC、访问拒绝及审计丢失均为零。该机在固定策略下的受管运行、重启、稳态与显式停止四个窗口均为原始双零。Rocky 9.9、10.3 的完整窗口同样为原始双零。Ubuntu 24.04.5 完成 DEB 装卸、双角色图形和受管回放验收。实体 GPU、PSU 与固件响应仍待实测。[本次正式实包记录](#正式实包的证据与结果) · [实包检验](../../scripts/test-package.sh)

## Unix 套接字和插件权限

管理员在守护进程配置中列出受信清单。`plugin-register` 只接受已加载的提供者 ID。清单、可执行 ELF 及单元文件经过属主和权限检查，专用本地 UID 与主 GID 在各清单间唯一，账户不能持有其他组或 `isg-admin` 权限。监管器在启动前和启动后核对 systemd 的实际单元属性。宿主再用 `SO_PEERCRED` 比对连接者的 UID、GID 和受管 `MainPID`，用 `SO_PEERGROUPS` 核对附加组。参考桥核对宿主 UID、GID 与有效 PID，SDK 也允许预先指定宿主 PID。清单的名称或握手字段本身不能建立身份。[监管器](../../crates/isgd/src/plugins.rs) · [专用账户](../../crates/isgd/src/plugins/identity.rs) · [内核凭证](../../crates/isg-telemetry-bus/src/plugin/peer.rs)

v2 仅接受遥测角色。套接字目录向专用账户授予查找权限，套接字单独授权连接。每条连接使用新会话，最多一个待应答请求。长度、JSON 结构、请求号、会话、目录版本、已授权设备、指标、单位和范围均在接收侧检查。双方丢弃携带辅助数据的帧。外部来源进入显示和录制，总线的控制接口另外要求受信后端标记和取用时的新鲜度。[会话](../../crates/isg-telemetry-bus/src/plugin.rs) · [目录与取样](../../crates/isg-telemetry-bus/src/plugin/catalog.rs) · [控制读取](../../crates/isg-telemetry-bus/src/lib.rs)

连接限时 3 秒，握手 2 秒，目录、取样与健康查询各 1 秒。每个提供者有独立任务和容量为 16 的事件队列，v2 取样入队失败即结束该会话。消费者按序处理关闭事件，将各源标为陈旧并保留最后一次可定龄采集的时间。心跳及重复样本不会延长有效期。重连按 1 至 30 秒退避，重新鉴权并枚举目录。录制使用另一条有界队列，写盘拥塞以丢帧记号反映。[传输实现](../../crates/isg-telemetry-bus/src/plugin/wire.rs) · [套接字回归](../../crates/isg-telemetry-bus/tests/plugin.rs) · [录制回归](../../crates/isg-telemetry-bus/tests/recording.rs)

Rocky 8 质量门禁另以能降权的测试进程完整运行 Unix 端点测试。每个合成提供者连接前降至专用测试 UID/GID，10 项主测试串行运行，覆盖不匹配的 PID、UID、主组、附加组、附带描述符、片段超时、重连旧会话、独立任务和真实零值。标为忽略的第 11 项由测试程序作为子进程入口实际调用。[端点及降权夹具](../../crates/isg-telemetry-bus/tests/plugin.rs)

## 受管插件的系统总线控制

为消除首轮 Rocky 8 记录的十二条拒绝，守护进程直接连接固定的系统 D-Bus 套接字。它先用 Unix 对等凭证核对监听套接字属于 UID 0、PID 1，再向总线查询 systemd 的唯一连接名，独立核实该连接也属于 UID 0、PID 1，并向该连接注册和固定受管单元。每次准入都直接读取 PID 1 的当前属性，四套发行版的实际接口均提供必需的 53 项属性签名、7 个管理方法和 3 个总线凭证方法。仅发行版明确报告旧接口缺少某个可选属性时采用相应旧版检查。Rocky 8 保留了对插件主单元及增补配置中普通 `ExecStart` 的校验。[单元管理](../../crates/isgd/src/plugins/manager.rs) · [进程与设备限制](../../crates/isgd/src/plugins/unit.rs)

如果能读取 PID 1 根目录，宿主用设备号与 inode 核对当前进程的根。移除能力的安装服务可能无权跟随 `/proc/1/root`。此时由已认证的系统管理器核对当前 PID 的所属服务、直接运行的已安装守护进程及根目录、镜像、挂载和共享命名空间配置。进程自身的执行映像还须与安装 ELF 的设备号和 inode 相同。这个受限服务无需读取 PID 1 的环境变量或调度文件。[宿主根与进程身份证明](../../crates/isgd/src/plugins/manager.rs) · [安装服务配置](../../packaging/systemd/isgd.service)

启动和停止请求均在订阅完成信号后提交。完成消息须来自已绑定的管理器、对应任务路径与编号、单元名且结果为 `done`。启动后重新检验单元约束、主 PID 与 16 字节调用标识，再开放提供者会话。超时清理仅取消仍能核对的本次任务，并在提交停止请求前重新读取调用标识。systemd 接受的 `StopUnit` 参数是单元名和作业模式。两次独立的身份核对之间仍可发生外部管理操作。使用 `fail` 作业模式以避免替换已排入的其他任务。[作业与停止条件](../../crates/isgd/src/plugins/manager.rs)

## 被动 HID

受管单元使用专用非特权身份、空能力集、`NoNewPrivileges`、独立设备和网络视图，只准 `AF_UNIX`，限制任务数、CPU 及内存。受管物理接口还须校验由清单指定的单个设备、只读挂载和两个绑定的 sysfs 属性。站点先按物理设备选择专用组，随包 udev 再设置 `0440`。参考桥核对字符设备类型、主次设备号、属主及专用组，打开前后核对设备身份、输入描述符和节点。生产读取器以 `O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC | O_NOCTTY` 打开节点，数据路径只调用 `read()`。套接字应答写往 Unix 流，模拟输入的写端仅属于测试夹具。[沙箱属性](../../crates/isgd/src/plugins/unit.rs) · [只读桥](../../crates/isg-plugin-sdk/src/linux.rs) · [udev 规则](../../packaging/udev/70-isg.rules) · [Linux hidraw 接口](https://docs.kernel.org/hid/hidraw.html)

首次审查时，读权限和只读打开仍允许系统处理某些 HID 控制请求。修订后的宿主要求所有单元使用 `DevicePolicy=closed` 或 `strict`。无物理授权时，`DeviceAllow` 必须为空。物理授权必须恰好是指定节点的 `r`，并要求系统服务管理器返回拒绝列表中的独立 `ioctl` 项和唯一的 `native` 系统调用架构。启动后，宿主另从受管 `MainPID` 的内核状态核对 `NoNewPrivs=1`、`Seccomp=2`。任一项无法验证即拒绝建立实体提供者会话。[单元属性与进程核对](../../crates/isgd/src/plugins/unit.rs) · [实体接入要求](../PLUGINS.md#实体-hid-的接入条件)

在 Rocky 8、9、10 和 Ubuntu 24.04 上各运行了一项无硬件探针。systemd 239、252、257、255 都回报本机 ABI、拒绝 `ioctl`、全局错误码 `EPERM`、`DevicePolicy=closed` 和空设备授权。非特权进程能正常读取匿名管道，针对同一管道的无副作用长度查询均返回 `EPERM`。这是对示例配置和内核过滤效果的实测。[实体单元配置](../PLUGINS.md#实体-hid-的接入条件)

离线合成报告覆盖单针超限、六针差值和断连。电流与固件告警各自保有时间和陈旧状态。作为在线提供者使用时，回放数据无法映射为本次启动的实时采集，故带陈旧标志。需要主动请求才上报的型号、实体插口归属及固件实测仍待硬件验证。[合成 HID 数据与在线桥](../../crates/isg-plugin-sdk/src/bridge.rs) · [HID 判据](../../crates/isg-plugin-sdk/src/hid.rs)

## Scanner 与 Safeguard+

守护进程先把设备身份、启动标识、任务 ID、基线曲线和锁同步写入恢复记录，再开始探测。普通调参写入受此记录闭锁。扫描前和各操作间检查可信温度、功率、电压与设备边界，达到阈值即走恢复。取消先返回 `restoring`。独立的恢复读回匹配完整基线后才能清理记录。身份或启动标识改变时禁止向替换设备恢复。失败任务的候选曲线不可应用。正常完成的候选仍需单独的管理请求和既有可逆试用。[扫描调度](../../crates/isgd/src/scanner.rs) · [恢复记录](../../crates/isgd/src/scanner/journal.rs) · [引擎](../../crates/isg-scanner-engine/src/job.rs)

在独立设备模拟进程上，活动扫描遇到已绑定连接器的持续告警时，守护进程先撤销后续探测并发出应急钳位。受检样例在扫描尚处 `restoring` 时已读回 200,000 mW。恢复曲线与锁后，功率仍为 200,000 mW，结果为 `aborted`，候选为空。钳位写入被拒、设备失联、维护、睡眠和进程重启有单独回归。公共 NVML 后端未具备受验证的逐点写入、读回与独立负载，扫描能力返回 `unsupported`。[保护调度](../../crates/isgd/src/lifecycle.rs) · [守护进程回归](../../crates/isgd/src/tests/v03.rs) · [实机范围](../HARDWARE-ACCEPTANCE.md)

审计中发现，若触发当下无法写入保护上限，早期候选有可能在恢复曲线后过早解锁。修订后的守护进程在有保护策略的扫描开始前写入保守恢复上限，触发时另存本次决定并在内存中闭锁。首次扫描保护修订在 Rocky 8 的 27 项原生守护进程回归中通过。隔离测试把守护进程的文件尺寸限制设为零，使两份保护记录均无法更新。独立模拟设备从 240 W 降至当时可达的 200 W。磁盘恢复后，任务仍为 `restore_failed`，无候选且普通写入被拒。重启时原记录要求 180 W，在设备仍只能降到 200 W 时继续闭锁。设备后来允许并独立读回了更低的 170 W，才完成恢复。另一项对照测试中，正常取消保留原有 240 W。当前实现会在派发钳位前尝试同步保存决定，文件系统持续阻塞时的延迟没有给定上限。实物响应时间与固件行为仍需测量。[故障注入与读回断言](../../crates/isgd/src/tests/v03.rs) · [恢复条件](../../crates/isgd/src/scanner.rs)

修订后的发行二进制在模拟设备上完成四锚点扫描，量出的步进是 10 MHz，得到 256 点曲线，压力置信度显示 90%，基线恢复成功。普通管理组账户随后完成 15 秒可逆试用，验收程序独立核对看门狗回滚和外部风扇归属。53 个扫描与压力评估黄金用例分别通过了 Rust 测试和独立 Python 参考实现。同一个守护进程以硬件模式在无 NVIDIA 设备的系统上验机，能力探测返回 `backend_unavailable`，基线和试写步骤均跳过。[黄金向量](../discovery/deep/vectors/oc-scanner.json) · [扫描手册](../OC-SCANNER.md) · [验机步骤](../HARDWARE-ACCEPTANCE.md)

## 桌面通知

仅已连接的 GUI 产生本地桌面通知。独立工作线程使用容量为 8 的队列，通过会话 Unix 套接字调用 `org.freedesktop.Notifications.Notify`。消息设置 `NoAutoStart`、空动作列表及紧急度。连接和调用共用 750 毫秒预算，失败后退避 10 秒，过期倒计时会丢弃。UI 的非阻塞投递、扫描任务和保护动作互相独立。以录制文件启动 GUI 时，实时控制连接和通知工作线程均不创建。[通知派发](../../crates/isg-gui/src/notify/mod.rs) · [会话总线](../../crates/isg-gui/src/notify/session_bus.rs) · [离线回放](../../crates/isg-gui/src/app.rs)

Rocky 8 原生测试启动真实的私有 `dbus-daemon`。通知服务名未注册时调用在规定时间内返回，随后注册测试接收器，核对实际到达的调用、无动作列表及 `NoAutoStart`。独立用例覆盖缺少会话套接字及拒绝非本地传输。这些证据涵盖 D-Bus 收发，桌面环境最终如何展示弹窗取决于该用户会话。[D-Bus 实际收发测试](../../crates/isg-gui/src/notify/session_bus/tests.rs)

## SELinux 审计方法与旧包兼容

整机安装脚本在启用 Enforcing 的 RPM 系统上要求内核审计和 auditd 同时工作。起止两个用户态标记各自产生内核审计事件。脚本按两者的序号统计整机 `AVC` 和 `USER_AVC`，包含安装、服务启动、角色窗口、回放插件、降级与移除。检查程序拒绝缺失或重复的标记，安装脚本还比较内核报告的丢失记录数。[安装与运行](../../scripts/test-package.sh) · [整机记录边界](../../scripts/test-package-audit.py)

旧版 RPM 在 Rocky 9 的默认 `sss files systemd` 名称服务配置下首次启动时，内核记录了 `isgd_t` 搜索 SSSD 目录的拒绝。首轮 0.3 回放另因 systemd 建立只读套接字挂载的普通文件占位符被拒而以 `226/NAMESPACE` 退出。两次错误分属旧、新版本，在进程身份与模块载入记录中均可区分。[模块源码](../../packaging/selinux/isg.te) · [安装回放验收](../../scripts/test-installed-provider.sh)

0.3 核心 RPM 随附可选的 `isg_v02_nss.pp` 供仍要运行原版 0.2 的管理员使用。Rocky 8 从编译后的 PP 解出 CIL，模块只有两条允许规则，分别让 `isgd_t` 遍历带 `sssd_var_lib_t`、`sssd_public_t` 标签的目录。此两条规则没有授予枚举目录、读写数据库或连接目录服务的权限。工具先把模块复制到 root 拥有的私有目录，核对原生构建时固定的 SHA-256，再向 targeted 策略库装载。已有同名模块会阻止安装。主动撤销时还会核对优先级与已登记模块的实际字节。[兼容规则](../../packaging/selinux/v02-nss.inc) · [构建流程](../../packaging/selinux/build.sh) · [兼容工具](../../packaging/selinux/v02-nss.sh)

0.3 将 systemd 在私有挂载中创建的普通占位文件和宿主的提供者套接字分作两个类型。系统身份数据库的监听者在 Rocky 9 是 PID 1，连接对象带 `kernel_t`，路径套接字带 `systemd_userdbd_runtime_t`。为 NSS 增加的 `connectto` 面向该内核对象类型，有名套接字连接另须通过路径权限。Rocky 10 还会读取同目录的 `io.systemd.DropIn` 链接并连接身份查询多路服务，其对端是 `systemd_userdbd_t`，主策略以单独的可选规则允许该连接。首轮候选通过子进程 `systemctl` 管理提供者。修订后的守护进程直接连接系统总线，自行核对 `/proc/1/root` 或向 PID 1 查询所属单元。模块保留对相应 procfs 目录的遍历及符号链接读取。上述权限均归守护进程或服务管理器，插件的 HID 权限另受专用类型约束。[SELinux 类型与授权](../../packaging/selinux/isg.te)

Ubuntu 24.04.5 的 DEB 安装、升级、降级及运行中卸载均完成。普通监控用户和管理组用户各在 X11 与 Wayland 上显示了 48 帧，权限读回分别为 `can_write=false` 和 `true`。由系统管理器启动的 v2 插件返回 16 项带陈旧标记的合成指标。Ubuntu 的独立 `ioctl` 过滤实测见本文的被动 HID 一节。SELinux 安装策略的证据取自 Rocky 的 Enforcing 系统。[实包验收](../../scripts/test-package.sh) · [安装后的提供者](../../scripts/test-installed-provider.sh)

首轮实包窗口所用的核心 RPM、守护进程和两份策略模块均以 SHA-256 对应到实际包内文件。[RPM 打包与装卸](../../packaging/rpm/isg.spec) · [SELinux 原生构建](../../packaging/selinux/build.sh)

| 工件 | SHA-256 |
| --- | --- |
| `isg-0.3.0-1.el8.x86_64.rpm` | `9b68cb915e286d8cc80abb1540a519beaae301beadce7ec5575fdd3f165359b1` |
| `isgd` | `73756af3ccb8efc415eeb4d4a3670d9b1abb24f54aecedc05300f104d89d2bc8` |
| 主模块 `isg.pp` | `69a7cb81491eb2aeb64ac3ad9e119ef4f101889233ce1c551207982a31c7a35f` |
| 可选 `isg_v02_nss.pp` | `f1a6e235278e743ced42a0e78c18aaffb130f05ade3c8fe2cb966cc2366083a9` |

## 首轮已安装的策略与实包窗口

三台均从运行内核的实际策略快照枚举了下列权限。此时主模块已在 targeted 策略中生效，可选旧版 NSS 模块已撤下。另一组检查通过已安装控制套接字取得服务端的内核 PID 和实际安全域，再读取受管系统服务的进程上下文及其 procfs 对象标签。守护进程、模拟器和提供者三个源域均采用强制模式。每台回放单元均以专用账户提供 16 项已绑定、带陈旧标志的合成指标。[内核访问判定](../../packaging/selinux/check-provider-policy.py) · [角色与运行域](../../packaging/selinux/check-client.sh) · [受管单元与进程](../../scripts/test-installed-provider.sh)

| 访问方向与对象 | 在受检策略中的有效权限 |
| --- | --- |
| 提供者 → 专用 HID 字符设备 | `getattr open read`。写、追加、映射、`ioctl` 均被拒。 |
| 提供者 → 回放文件及两份只读 sysfs 属性所属的普通文件类型 | `getattr map open read`。发行版基础策略带来的只读映射也计入此表。对 sysfs 文件系统本身仅有 `getattr`。 |
| 提供者 → 提供者套接字节点 | `getattr write`。`write` 是 Linux 对有名 Unix 套接字建立连接所需的节点权限。 |
| 提供者 → 控制套接字、模拟器套接字、GPU 设备类型 | 对相应的套接字节点、GPU 字符设备均无允许项。 |
| 守护进程 → 提供者实际 procfs 目录、状态文件及进程 | 目录仅 `search`。文件仅 `getattr open read`。进程类无允许项，包括 `ptrace`。procfs 授权按 SELinux 类型执行，代码读取具体的受管 PID 状态。 |

以下为 2026-12-08 UTC 的整机内核审计序号。Rocky 8 的测试系统此前曾装过旧版模块，此轮仍实际安装原版 0.2，再升级、独立核对运行中 0.3 策略，随后降级、重装并卸载。三台负载都使用了普通监控及管理账户。[安装测试顺序](../../scripts/test-package.sh) · [旧包迁移方法](../USER-GUIDE.md#el-的-nss-兼容策略)

| 系统 | 起止审计序号 | 原始 AVC | 原始 USER_AVC | 其中策略通知 | 真实访问拒绝 | 结果 |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| Rocky 8.10 | 9641–10446 | 12 | 10 | 10 | 12 | 未通过 |
| Rocky 9.9 | 4602–5511 | 0 | 0 | 0 | 0 | 通过 |
| Rocky 10.3 | 3082–3946 | 0 | 0 | 0 | 0 | 通过 |

Rocky 8 的四次 `systemctl` 调用均在 `isgd_t` 域内执行，各产生三次真实拒绝。两次是对 PID 1 的 `environ`、`sched` 普通文件的读取，一次是对根文件系统的 `getattr`。内核在强制模式下拒绝了这些操作。完整窗口实际记录了全部 12 条，审计序号为 10136、10137、10138、10139、10140、10141、10143、10144、10145、10147、10148、10149。三套整窗记录提取完毕时均观察到内核 `lost=0`。[整机统计边界](../../scripts/test-package-audit.py)

### Rocky 8 首轮策略重载通知

以下逐条列出 `USER_AVC` 的消息正文。日期均为 2026-12-08 UTC。每条都来自系统服务管理器实际运行的发行版 `dbus-daemon`，其域为 `system_dbusd_t`。内核成功载入的审计序号、DNF 事务和兼容模块装卸顺序均可对应。原始严格门禁将这十条与前述十二条拒绝一并报告为失败。[策略事务](../../scripts/test-package.sh) · [精确通知校验](../../scripts/test-package-audit.py)

| UTC | 通知审计序号 | 策略载入审计序号 | 对应事务 | 原始消息正文 |
| --- | ---: | ---: | --- | --- |
| 05:10:58.932 | 9672 | 9671 | 初装旧版前启用兼容模块 | `avc:  received policyload notice (seqno=2)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:14:21.765 | 9674 | 9673 | 安装原版 0.2 核心与桌面 | `avc:  received policyload notice (seqno=3)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:18:00.770 | 9814 | 9813 | 核心和桌面升级到 0.3 | `avc:  received policyload notice (seqno=4)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:21:21.539 | 9861 | 9860 | 升级后撤下兼容模块 | `avc:  received policyload notice (seqno=5)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:27:30.728 | 10171 | 10170 | 回退前重新启用兼容模块 | `avc:  received policyload notice (seqno=6)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:29:28.135 | 10173 | 10172 | 核心和桌面降级至 0.2 | `avc:  received policyload notice (seqno=7)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:31:51.794 | 10217 | 10216 | 卸载原版 0.2 核心 | `avc:  received policyload notice (seqno=8)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:33:45.946 | 10290 | 10289 | 旧版卸载后撤下兼容模块 | `avc:  received policyload notice (seqno=9)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:35:26.641 | 10292 | 10291 | 全新安装 0.3 核心 | `avc:  received policyload notice (seqno=10)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 05:37:24.422 | 10299 | 10298 | 卸载正在运行的 0.3 核心 | `avc:  received policyload notice (seqno=11)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |

### 首轮前两条原始 USER_AVC

两行均直接取自整机审计窗口。以下代码块保留 auditd 在消息正文和可读字段之间写入的分隔字节 `0x1D`（ASCII GS）。核对时按行取字节，保留 `0x1D`，去掉末尾换行。`seqno=2` 的 SHA-256 是 `8b06e0291de7cc66dfa41f705b643f584e46e21756f6105fb2dbd1db1f6b7735`，`seqno=3` 的 SHA-256 是 `5c5b6f14c0c316cc8c82c4e3fa2d5cd02d1384b16bf86e50e4a96f0379c9fcfa`。[原始记录解析](../../scripts/test-package-audit.py)

```text
type=USER_AVC msg=audit(1796706658.932:9672): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=2)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?'UID="dbus" AUID="unset" SAUID="dbus"
type=USER_AVC msg=audit(1796706861.765:9674): pid=776 uid=81 auid=4294967295 ses=4294967295 subj=system_u:system_r:system_dbusd_t:s0-s0:c0.c1023 msg='avc:  received policyload notice (seqno=3)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?'UID="dbus" AUID="unset" SAUID="dbus"
```

### 改用系统总线后的 Rocky 8 诊断

改用系统总线的首个诊断版本通过了总线身份校验，随后在查询自身所属的 `isgd.service` 时遇到策略拒绝。受管测试窗口为 12747–12848，原始 `AVC=0`、`USER_AVC=7`，期间没有策略重载。七条都是 systemd 执行的 `service:status` 真实拒绝，审计序号为 12757、12758、12759、12760、12761、12803、12839。请求源是 `isgd_t`，已安装守护单元当时带发行版通用标签 `systemd_unit_file_t`。修订后的包给该单元独立的 `isgd_unit_t` 标签。守护进程仅能查询该类型的服务状态。运行中升级和回退均由 RPM 重设已安装单元的上下文。[单元标签](../../packaging/selinux/isg.fc) · [策略权限](../../packaging/selinux/isg.te) · [RPM 重标记](../../packaging/rpm/isg.spec)

### 第二次工程诊断

Rocky 8 Enforcing 使用已安装的服务和 SELinux 域，加载单独编译的候选守护进程及主模块。现场监视器观察到 `StartUnit`，总线查询证明发送者就是 UID 0、`isgd_t` 域内的守护进程主 PID，接收者是 PID 1。提供者在专用非特权身份及 `isg_plugin_t` 域中运行。当前实现还在 Rocky 8 的守护进程原生测试中通过了 29 项，包含通过真实 D-Bus 消息检验即时属性读回、作业对象、单元身份和完成结果。[管理器与原生回归](../../crates/isgd/src/plugins/manager.rs) · [受管提供者验收](../../scripts/test-installed-provider.sh)

| 工程验证范围 | 起止审计序号 | 原始 AVC | 原始 USER_AVC | 策略重载 | 真实拒绝 |
| --- | --- | ---: | ---: | ---: | ---: |
| 工程载体安装至清理 | 13036–13162 | 0 | 3 | 3 | 0 |
| 受管服务完整运行 | 13071–13094 | 0 | 0 | 0 | 0 |
| 重启前至退出后 | 13074–13090 | 0 | 0 | 0 | 0 |
| 稳态只读查询 | 13082–13083 | 0 | 0 | 0 | 0 |

稳态采样持续 **15.580 秒**。重启前后守护进程主 PID 已改变，采样期间新守护进程和提供者主 PID 保持一致。采样前后都成功查询了角色、两个模拟设备、在线 v2 提供者及其 16 项陈旧合成指标。回放的 `last_poll_mono_ns` 均为零，检查保留了这一采集时间语义。重启前、采样前、采样后的内核策略和已安装主模块哈希一致，策略序号一直为 16，`lost=0`。[固定策略与采样条件](../../scripts/test-package-audit.py) · [在线回放](../../crates/isg-plugin-sdk/src/bridge.rs)

运行中的内核允许守护进程查询自己单元的 `status`，拒绝启动或停止自身单元，也拒绝打开和读取单元正文。对普通 systemd 单元，`status`、`start`、`stop` 都被拒绝。对专用插件单元允许这三项操作。读取 PID 1 的 `environ` 和 `sched`、跟踪 PID 1、通过 `/run/systemd/private` 连接、通过 `systemctl` 执行新程序，以及对首轮记录中 `fs_t` 根文件系统的 `getattr` 均被拒。实际使用的系统总线套接字可连接，且 PID 1 与守护进程获准双向发送 D-Bus 消息。[活动内核权限检查](../../packaging/selinux/check-provider-policy.py) · [单元标签](../../packaging/selinux/isg.fc)

在这次诊断中，系统管理器记录了回放提供者在守护进程关闭时成功退出。已建立的会话读到套接字 EOF 时，SDK 成功返回，回放进程退出。管理器对已结束的调用会跳过停止请求。第二次诊断只观察到 `StartUnit`，其显式 `StopUnit` 检查未通过。[提供者会话关闭](../../crates/isgd/src/plugins.rs) · [SDK 退出](../../crates/isg-plugin-sdk/src/linux.rs) · [停止与调用身份](../../crates/isgd/src/plugins/manager.rs)

| 第二次诊断工件 | SHA-256 |
| --- | --- |
| 工程守护进程 | `1692f2e5aee49a39af7a13ffb2689af74f1ffb2f2375deec7ece5b57bf389a34` |
| 实际载入的主模块 `isg.pp` | `901e91617b32259bf3d187f8ef5e35d0632e8074a19c963e461339ac88a3652e` |
| 稳态内核策略快照 | `072c04906da5521d4102f795be942da728b77cc7b931634cc3a99d801dbb1f60` |
| 工程载体整窗原始审计回执 | `d4dd6de4c78e8fb617f16a0523446efaf5d2ba7a48c0b5a8c88069f86e594f01` |

### 受控停止的第三次与第四次工程诊断

第三次诊断的私有观察器未通过自身校验，该次结果未计作显式停止成功。第四次在同一守护进程与主策略上重复观测。稳态只读采样持续 **15.576 秒**，前后均观察到在线 v2 提供者及 16 项陈旧的合成指标。随后测试暂时挂起已认证的回放提供者，内核报告状态为 `T (stopped)`。其主 PID、进程启动时刻和 systemd 调用标识与挂起前一致。测试期间没有手工恢复该提供者。[受管会话](../../crates/isgd/src/plugins.rs) · [调用身份与停止条件](../../crates/isgd/src/plugins/manager.rs)

两份系统总线观测记录均显示，先前调用 `StartUnit` 的同一连接发出了 `StopUnit("isg-plugin-labpsu.service", "fail")`。总线凭证将发送者对应到 `isgd_t` 域内的守护进程主 PID，接收者为 UID 0、PID 1。停止请求的消息序号是 183。PID 1 对该请求返回作业路径 `/org/freedesktop/systemd1/job/39695`。同一管理器随后发出 `JobRemoved`，携带编号 39695、相同路径和单元名，结果为 `done`。受控停止窗口内仅有一条内核审计事件，序号 14134，由 PID 1 对该单元记录 `SERVICE_STOP res=success`。最终读回 `ActiveState=inactive`、`MainPID=0`、`Result=success`。[D-Bus 作业和结果核对](../../crates/isgd/src/plugins/manager.rs)

| 第四次工程验证范围 | 起止审计序号 | 原始 AVC | 原始 USER_AVC | 策略重载 | 真实拒绝 |
| --- | --- | ---: | ---: | ---: | ---: |
| 工程载体安装至清理 | 14114–14149 | 0 | 3 | 3 | 0 |
| 受管服务完整运行 | 14120–14145 | 0 | 0 | 0 | 0 |
| 重启前至退出后 | 14123–14141 | 0 | 0 | 0 | 0 |
| 稳态只读查询 | 14131–14132 | 0 | 0 | 0 | 0 |
| 受控停止 | 14133–14135 | 0 | 0 | 0 | 0 |

重启前、采样前及采样后，内核策略和主模块哈希都与第二次诊断使用的对应字节相同。第四次固定策略运行窗口的策略序号为 22，`lost=0`。系统总线受控停止原始记录的 SHA-256 为 `4c9dd0a468ec874712cd5d84dadd2f4fa79486bd5edf9a653bfecf5211009042`，该次工程载体完整审计回执为 `e5c2303c75380f9f08eae53115d5207bbfec076abff50cf13701fbcbc0cf4c93`。该结果验证了工程环境中的显式停止分支。[固定策略窗口](../../scripts/test-package-audit.py)

### 诊断中出现的原生重载通知

第一、二、四次工程诊断均在安装此前构建的测试载体 RPM、单独加载候选策略、移除载体时各触发一次策略载入。表中为这三次诊断的九条 `USER_AVC` 消息正文，时间均为 2026-12-08 UTC。首个诊断的工程载体窗口 12514–12852 共记录 10 条 `USER_AVC`，另七条是前述对单元状态的真实拒绝。第二次和第四次的通知全部在各自的重启及稳态窗口之外。工程载体的原始总数单独报告，正式发行包生命周期采用下节的独立判定条件。[正式策略事务核验](../../scripts/test-package-audit.py)

| 诊断 | UTC | 通知序号 | 载入序号 | 工程事务 | 原始消息正文 |
| --- | --- | ---: | ---: | --- | --- |
| 1 | 06:06:55.458 | 12641 | 12640 | 安装测试载体 RPM | `avc:  received policyload notice (seqno=12)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 1 | 06:08:49.454 | 12746 | 12745 | 装载本次候选主模块 | `avc:  received policyload notice (seqno=13)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 1 | 06:12:12.820 | 12850 | 12849 | 卸载测试载体 RPM | `avc:  received policyload notice (seqno=14)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 2 | 06:15:30.029 | 13067 | 13066 | 安装测试载体 RPM | `avc:  received policyload notice (seqno=15)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 2 | 06:16:55.105 | 13070 | 13069 | 装载本次候选主模块 | `avc:  received policyload notice (seqno=16)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 2 | 06:19:15.222 | 13160 | 13159 | 卸载测试载体 RPM | `avc:  received policyload notice (seqno=17)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 4 | 06:33:59.602 | 14116 | 14115 | 安装测试载体 RPM | `avc:  received policyload notice (seqno=21)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 4 | 06:35:13.647 | 14119 | 14118 | 装载本次候选主模块 | `avc:  received policyload notice (seqno=22)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 4 | 06:37:13.797 | 14147 | 14146 | 卸载测试载体 RPM | `avc:  received policyload notice (seqno=23)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |

### 正式实包的判定条件

Rocky 8 正式包整窗只可接受发行版 `dbus-daemon` 的原生 `received policyload notice`。检查程序核对 `dbus.service` 的身份及发行版二进制摘要，将每个通知序号对应到该次包或兼容模块事务前后的内核策略序号和 `/usr/sbin/load_policy` 成功写入的审计记录。其余 `AVC`、`USER_AVC`、访问拒绝及起止的内核 `lost` 计数须全部为零。策略冻结后重新启动服务，并在独立稳态窗口实查模拟设备与提供者，两个窗口都必须是原始双零且无策略重载。Rocky 9、10 的整个正式包生命周期仍要求原始双零。[范围和事务核验](../../scripts/test-package-audit.py) · [误判拒绝回归](../../scripts/test-package-audit-rejections.py) · [原生发布检验](../../scripts/test-package.sh)

### 首次正式冷启动尝试

首次正式运行从审计序号 1874 开始。系统启动时，内核已在序号 3 成功装入基础策略。首次兼容模块事务开始于 1934，内核在 1964 成功载入策略，原生 D-Bus 在 1965 报告 `seqno=2`。测试当时要求共享状态页从 0 变为 1，读到 2 即停止。原程序退出时自动撤销模块，新的成功装载和通知分别在 2001、2002，对应 `seqno=3`。记录收集至 2096，缺少结束标记。该轮保留为未完成的正式尝试。[审计代次核验](../../scripts/test-package-audit.py)

Linux 4.18 在首次分配 SELinux 共享状态页时把其中的策略序号初始化为 0。内核访问判定另行报告当前策略代次。正式重跑在尚未安装产品包及测试模块时先读取了这两个值，分别为 0 和 1。启动日志保留基础策略载入的序号 3，auditd 接管后至观测时没有其他策略载入，强制模式有效，`lost=0`。每项事务都以实际访问判定代次核对前后恰好递增 1，再与真实载入和通知逐项比对。[Linux 4.18 状态页](https://github.com/torvalds/linux/blob/v4.18/security/selinux/ss/status.c#L47-L62) · [内核访问判定的代次](https://github.com/torvalds/linux/blob/v4.18/security/selinux/ss/services.c#L898-L905) · [验证程序与反例](../../scripts/test-package-audit-rejections.py)

## 正式实包的证据与结果

最终测试源归档的 SHA-256 为 `bd6c957bbec2a151e8036c8f948ae8e3f85c18f74f4504cb617862be5df81ae5`。两次独立的干净 Rocky 8 构建使用同一组 Rust 输入和发行配方。直接比较两份原始归档中的 `isgd`、`isgctl`、`isg-sim`、`isg-gui`，四者均逐字节相同。再分别从 RPM 与 DEB 解出实际安装文件核对。RPM 中提供者路径的 `isgctl` 也与所列客户端字节一致。[双构建逐字节比较](../../scripts/verify-reproducible.sh) · [RPM 打包](../../packaging/rpm/isg.spec)

| 实际发行字节 | SHA-256 |
| --- | --- |
| 首次构建归档 | `15719187f770c1dcb50ee118ceff23acde65419d83c7aac1b013f980496c84aa` |
| 独立第二次构建归档 | `0f3699e02431ae38e2750d8b16651e719331f20175ef95918a47292a18dafcc9` |
| `isgd` | `262bb7184f6a8562a21c4448aae449e220ae42d068954817fa1408a302e40891` |
| `isgctl` | `f55e10b8d0b33bf4fb87b6922f59aa10c1e8935ea48dd8f9e7c5f11ba89ec25b` |
| `isg-sim` | `cb0bdbab9d6e2e8185bcaaa16106edda8a151d2c5a9ebb9fba60aeb0cc748384` |
| `isg-gui` | `ac022b0113989d34d114aa213eb638da91b9a6f62535dd8d356d73e7ac1025e5` |
| `isg-0.3.0-1.el8.x86_64.rpm` | `36c699da14a724007d09f96aada7621d9216170f738da528255049d1158c4685` |
| `isg-gui-0.3.0-1.el8.x86_64.rpm` | `05676c0ebbda7348322b07ebbce32a88d55c87c2c11e03f2ea3923cb295fc03e` |
| `isg_0.3.0-1_amd64.deb` | `88a0034035a80479810d459aa24eb30d09f4c4d54d6af55b758bade9bbf72af1` |
| `isg-gui_0.3.0-1_amd64.deb` | `a9ae268fe39b22e64fbfe804597520b7ed2eadf7356588ea8c48e49430538596` |
| 主模块 `isg.pp` | `901e91617b32259bf3d187f8ef5e35d0632e8074a19c963e461339ac88a3652e` |
| 可选旧版模块 `isg_v02_nss.pp` | `f1a6e235278e743ced42a0e78c18aaffb130f05ade3c8fe2cb966cc2366083a9` |

四套系统分别在新启动后验收本地安装包。三套 Rocky 在全系统强制模式下实际安装 0.2、升至 0.3、回退至 0.2，再全新安装并在服务运行时卸载 0.3。安装程序保存一份全类型内核审计，独立采集另取一份。按起止标记逐行比对，两份记录一致。表中保留原始事件计数和绝对丢失计数。[生命周期和运行时采样](../../scripts/test-package.sh) · [未过滤审计检查](../../scripts/test-package-audit.py)

| 系统 | 完整起止审计序号 | 原始 AVC | 原始 USER_AVC | 已配对通知 | 其他 AVC 或 USER_AVC | 真实拒绝 | 起止 lost |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| Rocky 8.10 | 853–1175 | 0 | 10 | 10 | 0 | 0 | 0 → 0 |
| Rocky 9.9 | 548–1416 | 0 | 0 | 0 | 0 | 0 | 0 → 0 |
| Rocky 10.3 | 566–1293 | 0 | 0 | 0 | 0 | 0 | 0 → 0 |

| 系统 | 整机全类型原始审计 SHA-256 | 0.3 固定运行期内核策略 SHA-256 |
| --- | --- | --- |
| Rocky 8.10 | `44dbb0c9679b8b2b741710df3668fd9526c238517030e81f4a8049941e0432a3` | `072c04906da5521d4102f795be942da728b77cc7b931634cc3a99d801dbb1f60` |
| Rocky 9.9 | `4b5896449724a862695711e77f024859a68260507ba25dcdfa507765a39ec36d` | `f2c4f1a2d188230c433251df73380a065dadcaee53ba41cb5934c6272edb6ea1` |
| Rocky 10.3 | `1c2b77317f42c67df1c67675f38087139fc3ed8e2aeac2937d916bc9bbb1fe12` | `a978790802296773e7caefb2b745118ccbb4a4acce166c8a2e8c517a70855eb0` |

三套 Rocky 的运行策略均导出并核对了优先级 200 的主模块，固定策略期间可选旧版 NSS 模块已撤下。`isgd_t`、`isg_sim_t`、`isg_plugin_t` 的内核访问判定均处于强制模式。守护进程能查询自身单元状态和管理专用插件单元，内核拒绝它启动或停止自身单元、读取单元正文、管理普通单元、执行 `systemctl`、读取 PID 1 的普通文件或跟踪 PID 1。受管进程的 procfs 目录只准搜索，状态文件只准 `getattr open read`。插件无法写 HID、调用其 `ioctl`、连接控制或模拟器套接字。以上结果均由实际运行的进程、安装文件标签与对应主机内核策略取得。[活动内核判定](../../packaging/selinux/check-provider-policy.py) · [策略源码](../../packaging/selinux/isg.te)

Rocky 9 另在 855–986 复核重启、921–922 复核 15.594 秒稳态。Rocky 10 对应区间为 876–1031 和 954–955，稳态持续 15.325 秒。两机这四个子窗口均无原始 AVC、USER_AVC、拒绝、丢失或策略重载。四套发行版均在卸载后核对了包、可执行文件、单元、套接字和测试身份的清理结果。[受管进程验收](../../scripts/test-installed-provider.sh)

### Rocky 8 正式包的四个固定策略窗口

| 范围 | 起止审计序号 | 原始 AVC | 原始 USER_AVC | 策略重载 | 起止 lost | 起止策略代次 |
| --- | --- | ---: | ---: | ---: | --- | --- |
| 完整受管运行 | 1056–1087 | 0 | 0 | 0 | 0 → 0 | 5 → 5 |
| 守护进程重启 | 1057–1086 | 0 | 0 | 0 | 0 → 0 | 5 → 5 |
| 稳态只读采样 | 1065–1077 | 0 | 0 | 0 | 0 → 0 | 5 → 5 |
| 暂停提供者后的受控停止 | 1078–1081 | 0 | 0 | 0 | 0 → 0 | 5 → 5 |

稳态读数跨 15.579 秒。前后都能查询两个模拟设备、专用账户运行的 v2 回放提供者及其 16 项带陈旧标记的指标。重启前后守护进程主 PID 已改变，整个稳态的守护进程和提供者身份保持一致。三个策略快照哈希相同。八个窗口边界均从本次启动的内核单独取得丢失计数与策略代次。[采样和边界](../../scripts/test-package-audit.py)

正式 RPM 的守护进程主 PID 6235 处于 `isgd_t`，受管回放进程 PID 6259 处于 `isg_plugin_t`。两者的实际执行映像与已安装 RPM 的文件摘要相同。受控暂停前后，提供者的 PID、进程启动时刻和 systemd 调用标识一致，内核状态为 `T (stopped)`。两个独立的总线监视记录均显示，同一连接先调用 `StartUnit`，再调用 `StopUnit("isg-plugin-labpsu.service", "fail")`。两次查询发送者和接收者凭证均成功，发送者对应上述守护进程，接收者为 UID 0、PID 1。[已安装程序和进程核对](../../tests/installed_provider_stop.py)

停止请求序号 183 对应的回复给出 `/org/freedesktop/systemd1/job/3423`。PID 1 随后为同一作业号、路径及单元发送 `JobRemoved`，结果为 `done`。受控停止区间有两条内核 `SERVICE_STOP`，序号 1079 属于提供者，1080 属于守护进程，两者均由 PID 1 记录成功。提供者终态为 `inactive`、`MainPID=0`、`Result=success`。完整总线原文 SHA-256 为 `5bb80eadb4d175e46fca6e498d6cda42b4e531d9d69ab441ba3adb793fe71cec`，固定窗口的全类型审计 SHA-256 为 `bd525a781d27e33ec4922c427cd47c6263eaeac87852b38546ce46bf4ac91283`。[受控停止核验](../../tests/installed_provider_stop.py)

### Rocky 8 正式包的十条策略通知

以下均为 2026-12-08 UTC。每条的 UID、PID、SELinux 域与运行中的发行版 `dbus.service` 对应。每笔事务的起止内核访问判定代次恰增 1，恰有一次成功的 `MAC_POLICY_LOAD`，并与同序号、同时间、同审计会话的 root `/usr/sbin/load_policy` 成功写入对应。涉及 RPM 的事务列出 DNF 对核心包记录的实际 `SOFTWARE_UPDATE` 序号。其余四笔为独立的兼容模块装卸。首笔事务由序号 913 的 `0-avd-1` 开始，在 916 的 `2-avd-2` 提交。其后各笔事务的状态页与判定代次一致。[通知与载入核验](../../scripts/test-package-audit.py) · [包和模块事务](../../scripts/test-package.sh)

| UTC | 通知审计序号 | 内核成功载入序号 | DNF 序号 | 对应事务 | 原始消息正文 |
| --- | ---: | ---: | ---: | --- | --- |
| 08:01:58.679 | 915 | 914 | — | 初装 0.2 前启用兼容模块 | `avc:  received policyload notice (seqno=2)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:04:04.247 | 954 | 953 | 955 | 安装原版 0.2 核心与桌面 | `avc:  received policyload notice (seqno=3)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:06:28.491 | 962 | 961 | 969 | 核心与桌面升级至 0.3 | `avc:  received policyload notice (seqno=4)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:08:46.139 | 974 | 973 | — | 升级后撤销兼容模块 | `avc:  received policyload notice (seqno=5)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:14:56.473 | 1137 | 1136 | — | 回退前重新启用兼容模块 | `avc:  received policyload notice (seqno=6)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:16:39.278 | 1141 | 1140 | 1142 | 核心与桌面降级至 0.2 | `avc:  received policyload notice (seqno=7)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:19:03.964 | 1154 | 1153 | 1155 | 卸载原版 0.2 核心 | `avc:  received policyload notice (seqno=8)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:20:58.448 | 1159 | 1158 | — | 旧版卸载后撤销兼容模块 | `avc:  received policyload notice (seqno=9)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:23:46.392 | 1163 | 1162 | 1164 | 全新安装 0.3 核心 | `avc:  received policyload notice (seqno=10)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |
| 08:26:20.980 | 1172 | 1171 | 1173 | 卸载运行中的 0.3 核心 | `avc:  received policyload notice (seqno=11)  exe="/usr/bin/dbus-daemon" sauid=81 hostname=? addr=? terminal=?` |

十笔逐项配对回执的 SHA-256 为 `ed39ec9196906df275a195d1d1fcd019566616648edc4911bb2a9dc6c23dfa0a`。首笔冷启动基准、全部通知序号、成功系统调用与 DNF 或兼容模块装卸均有原始记录。正式窗口沿用 Rocky 8 对上述通知的窄例外，其余事件按原始计数判定。[整机审计判定](../../scripts/test-package-audit.py)

Ubuntu 的独立正式 DEB 日志 SHA-256 为 `bd0a6f5d75d01a272d45050db8c959b32100d4f6297dc898b50041778eb1372e`。监控和管理用户分别在 X11 与 Wayland 上显示 48 帧，实际权限依次为只读和可写。安装的 v2 提供者返回 16 项合成指标。另用相同发行字节在 Ubuntu 运行 14 项端到端测试，全部通过。该组夹具量得 7 MHz 步进、四个锚点、256 个候选点、90% 压力置信度及 30 秒看门狗。独立的发行演示使用 10 MHz 步进和 15 秒试用。测试集还验证 200,000 mW 保护上限和原版 0.1、0.2 客户端，完整端到端日志 SHA-256 为 `f4a8ad9a2a511ab9269a58d0c5ab6b02943e0ac12207d310d556e8c55ed5bba9`。[端到端夹具](../../tests/v03_e2e.py) · [硬件验收范围](../HARDWARE-ACCEPTANCE.md)

两次独立构建、原包、ELF 与 SELinux 模块的对照清单 SHA-256 为 `ed2867544ee968fad0b73144b805b5d83b543f6f1069c3458dcd541deef35d71`。实体 GPU 扫描、PSU 告警接线与固件响应时间仍待硬件验证。[硬件验收](../HARDWARE-ACCEPTANCE.md)
