# Phase 2.5 安全审计

2026-12-07 · 防御性代码审读与 Linux 黑箱复验

**签收通过。** 审计员在 Ubuntu 24.04.5 上，以同一组正式 GNU 发行件复验了 4 项路径与恢复检查、13 项公开接口授权与互斥检查，以及 2 项正规插件单元的整机检查。发现的状态目录、模拟器对端身份与响应边界、插件组权限与挂载映射、未运行 unit 的启动问题均已修复并复验。设备侧输入使用两张独立虚拟卡。实机风扇、GPU 固件、数字电源和厂商驱动按设备单独签收。[实机验收](../HARDWARE-ACCEPTANCE.md)

最终发行清单的四个条目均通过 `sha256sum -c`。`BUILD-INFO` 记录的 Rust 编译输入 SHA-256 为 `44f718fd6bc39469dccaeed65fa3f50f4b99d07fc95ef91ce4025c9152bd84ed`。审计员将三个 ELF 复制到专用目录，在运行前分别再次计算摘要。

| 程序 | 本次签收的 SHA-256 |
| --- | --- |
| `isgd` | `426cc82961b82c966a18c8aa165d28fa083a3dc49dccf69c990262ce2e56db8e` |
| `isgctl` | `03f90b7e1e3c30f691bf1264a9574b5d053733c25dd4ba6e23f985e207e2a2d9` |
| `isg-sim` | `28bd8d9f3e9762ad4168f9e836c62d99f8061469a172d561a8d02d402e5f164c` |

## 证据与环境

| 环境或输入 | 实际核验 |
| --- | --- |
| Ubuntu 24.04.5 LTS，x86-64，Linux 6.8.0-151-generic，systemd 255 | 审计员在专用目录启动两个 root 身份的临时 systemd 服务，模拟器使用 `Type=notify`。公开服务与独立设备各有自己的状态目录和 socket。通过正式 GNU `isgctl` 核对了两张不同 UUID 的卡。测试 GID 只在该控制服务的组数据库视图中可见。 |
| 状态存储修复版 Linux 测试程序 | 审计员独立复跑。非特权测试身份的祖先权限用例 2/2，单独以 root 执行的 sticky 目录与异主目录用例 1/1，持久化与跨进程恢复用例 14/14。祖先权限测试 ELF 的 SHA-256 为 `0701cdc8d706c83b4e079292058dd908c1fdb23308964a246bce60a89b8b8bcc`。 |
| Rocky Linux 8.10，SELinux Enforcing | 前序整机测试由主验收组实测了包内 `isgd_t` 与 `isg_sim_t`、两卡 CLI 及 `READY=1`。最初向继承通知 socket 发送报文时出现 AVC，补充最小 `unix_dgram_socket sendto` 后通过。正式 RPM 的整机与发行版证据在[发行与 ABI 审计](02-distro-abi-audit.md)中单列。 |

## 公开控制接口与互斥

公开 socket 为 `0666`。进程独立识别每个已连接的对端，写授权取自内核 UID、主 GID 和 `SO_PEERGROUPS` 补充组。补充组首次缓冲区容纳 32 项，按内核返回的所需长度重试，异常长度或查询错误拒绝该组授权。变更命令默认要求写权。`probe-caps`、`status`、`watch`、离线 V/F 编辑或规划、风扇及保护状态、配置列举和查看为明确的只读集合。通过授权的请求进入同一条串行设备队列。[权限实现](../../crates/isgd/src/os.rs) · [命令分类](../../crates/isg-protocol/src/rpc.rs) · [Linux 补充组 ABI](https://github.com/torvalds/linux/blob/v6.8/net/core/sock.c#L1702-L1723)

在两卡模拟服务上，普通 UID 成功执行枚举、定卡状态和一次订阅。修改维护状态返回 `-32003`，再次读取仍为原值。只持有测试补充组及只持有测试主组的身份均成功修改状态。41 个补充组、目标 GID 位于前 32 项之后的身份也能正确授权。root 把原值恢复。普通 UID 无法打开 `0600` 的独立设备 socket。

守护进程先取得 socket 文件锁，再取得持久目录中的控制租约。独立恢复使用相同入口。公开 socket 的祖先须由 root 或服务 UID 控制，共享祖先只接受由 root 拥有且有 sticky 位的目录。叶目录禁止其他身份写入。已有普通文件、符号链接或仍有监听者的 socket 均不能替换。退出清理先比较所记录的设备号与 inode。黑箱中，同 socket 的第二进程以及换 socket 复用同一状态目录的第二进程均被拒，预置普通文件保持原内容。[运行入口](../../crates/isgd/src/main.rs) · [socket 与租约](../../crates/isgd/src/os.rs)

公开协议先校验 4 字节大端长度，再为 1 至 65,536 字节正文分配空间。重复键、深度超限、未知字段与非法类型在派发前拒绝。请求读取等待 5 秒，响应写等待 3 秒，每个 daemon 最多接收 32 个同时在线的公开客户。独立实测中，未知参数返回 `-32602`，同一连接随后成功执行有效查询。连接权限反映建立连接时的内核凭证。提交新组名单后，成功重载会关闭旧客户。长时订阅使用同一批连接名额，新管理员连接也受该上限约束。[帧与错误](../../crates/isg-protocol/src/rpc.rs) · [请求派发](../../crates/isgd/src/ipc.rs) · [有界 JSON](../../crates/isg-protocol/src/json.rs)

## 持久状态与故障恢复

源码审读发现，自定义路径原先只检查叶目录。运行中的 fd 能继续指向原目录，但重启或独立恢复会重新解析路径。修复后，每层先基于已固定的目录 fd 验证所有者与写权限，再以 `openat`、`O_DIRECTORY` 和 `O_NOFOLLOW` 向下遍历。Linux 用 `O_PATH` 支持只有遍历权的受信祖先。新建子目录时单独取得可同步的父目录 fd。root 拥有的 sticky 祖先仍可使用，每个子项继续验权。测试覆盖危险祖先下已存在和未创建的叶路径、恢复原权限后的重开，以及 root:1777 下异主 0555 子目录的拒绝。[状态路径](../../crates/isg-config/src/storage.rs) · [祖先权限回归](../../crates/isg-config/tests/ancestor_permissions.rs)

卡文件名由规范化 BDF 派生。常规文件须为服务所有、单硬链接，禁止其他身份写入。文件读写从固定目录 fd 发起，拒绝跟随链接。更新在同一把 journal 锁下读取并验证事务和设备身份，再独占创建同目录临时文件，写入、同步文件、原子重命名并同步目录。恢复写入前先持久认领一次预算。14 项复验覆盖路径被替换后旧 fd 仍指向原状态、硬链接和符号链接拒绝、未来 schema 字节保留、回撤后的旧回执、重开后的风扇控制权和两个独立进程竞争同一次恢复认领。[存储回归](../../crates/isg-config/tests/persistence.rs) · [恢复认领](../../crates/isg-config/src/trials.rs)

## 外部遥测来源与控制隔离

提供者会话、目录和样本必须匹配授权来源、角色、设备、通道、单位、数值范围和采样代次。来源每页最多 32 项、合计 256 项，帧上限 65,536 字节，插件 JSON 深度上限 8。异步未请求数据、附带控制消息及错误会话响应终止该连接。插件流登记为非控制来源，`fresh_for_control` 同时要求可信来源与新鲜样本。模拟时间与真实设备时间没有映射时，插件数值失去可用的时间证明。过期、缺测、未知时间和真实零值有各自的状态表示。[提供者接入](../../crates/isg-telemetry-bus/src/plugin.rs) · [来源范围和时间](../../crates/isg-telemetry-bus/src/plugin/catalog.rs) · [控制输入资格](../../crates/isg-telemetry-bus/src/lib.rs)

审计员独立复跑真实 Linux UDS 的 6 项遥测集成测试，另有一个由父进程调用的辅助入口。这组测试验证错误的 PID、UID、主组、补充组在 Hello 前被拒，以及来源与单位不符、发送附带控制消息、超时晚回和旧会话失效。输入合法时能展示真实零值，控制通道仍无法读取该插件值。另以确实带有额外补充组的非特权测试身份单独复跑组鉴权，验证该登录身份被拒。[遥测集成回归](../../crates/isg-telemetry-bus/tests/plugin.rs)

## 模拟器的私有状态与设备连接

原实现会沿自定义路径递归创建目录，并直接打开已有状态和暂存文件。修订后的 Linux 实现逐层固定目录 fd，检查祖先、叶目录和保留文件。文件须为服务身份拥有的单链接常规文件并排除其他写者。替换快照时独占创建新暂存文件，核对 inode 后才改名并同步目录。运行目录和状态目录各有互斥控制。[模拟器存储](../../crates/isg-sim/src/storage.rs) · [路径回归](../../crates/isg-sim/tests/storage_paths.rs)

客户端先打开并核对只允许所有者访问的 socket inode，向固定 inode 连接，再核对名称仍对应原 inode、`SO_PEERCRED` 对端 UID 等于服务有效 UID，最后才发第一帧。运行在 `isgd_t` 时还核对模拟器对端为 `isg_sim_t`。每个私有帧仍限制为 65,536 字节。每次普通设备交换限制为 1 MiB 和 15 秒，独立 `inspect` 观察使用 128 MiB 和 120 秒，另有线上编码字节数与帧数上限。空分段、超限及超时均终止该次流。完整观察历史超出预算时会明确报错。[私有设备连接](../../crates/isg-sim/src/socket.rs)

审计员在 Ubuntu 独立执行了修订版。分段/时限/进程寿命 5/5、状态路径 5/5、socket 测试程序 8/8 均通过，最后一组包含两个测试子进程入口。以 root 执行的异主 uid 用例核对监听身份拒绝时收到的请求字节数为零。另从正式命令入口验证了可写状态祖先、可写模拟器状态目录、可写端点目录和不合适端点的拒绝，以及恢复权限后的正常重开。对应组件 `isg-sim` 的 SHA-256 为 `f30a5d80d72e85ecd3cb5c93da96e2144116d5b7db81902ab94ee9259733ee42`。[socket 回归](../../crates/isg-sim/tests/socket.rs)

## systemd 插件单元与内核身份

插件启动预检需区分管理员安装的 unit 所声明的身份与内核实际交付的连接。systemd 的 `SupplementaryGroups=` 会扩展账号数据库中的组。只读 bind 的源由宿主管理，在 `RootDirectory=` 模式下目的位于沙箱内。部分命令标志可改变进程的执行权限。整改前，主 GID、挂载属性字符串和 `ExecStart` 路径不足以核对这些条件。[systemd 身份与挂载语义](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html) · [systemd 服务命令语义](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html)

监管器要求固定专用 UID/GID 和 `DynamicUser=no`，核对 NSS 主组、补充组和其他账号是否共用该 UID 或主组。读取 PID 1 的结构化执行与挂载属性，核查 root 控制的清单、unit、drop-in 及可执行 ELF。`RootDirectory` 模式须将批准的 ELF 正确映入镜像，另一受支持模式显式遮盖 `/run` 和 `/sys`，并只读映入批准的 ELF。两种模式均要求以只读 bind 暴露自己的 endpoint，拒绝额外绑定。正常启动后再次核验 unit、`MainPID` 和 `InvocationID`。握手前从实际连接核对 UID、主 GID、PID 及全部补充组。在缺少扩展执行属性的系统上，监管器进一步核对 root 控制的普通启动命令。[监管实现](../../crates/isgd/src/plugins.rs) · [专用身份](../../crates/isgd/src/plugins/identity.rs) · [挂载与命令](../../crates/isgd/src/plugins/unit.rs) · [内核对端](../../crates/isg-telemetry-bus/src/plugin/peer.rs)

Ubuntu 首次整机验证发现，已安装且未运行的静态 unit 可在一次 `systemctl show` 与另一连接的 `GetUnit` 之间被 PID 1 回收。合法提供者连续五次收到 `NoSuchUnit`，未进入握手。修订版在属性核验期间通过同一系统总线连接持有单元引用。复验时，审计员安装仅用于本次的静态显示提供者和专用账号，让 `isgd` 自行启动它。在同一 `InvocationID` 内，`session.hello` 与后续 `display.present` 均获响应。报告的 PID 等于 systemd `MainPID`，实际 UID、主 GID 与全部补充组符合绑定，`CapEff` 为零，`NoNewPrivs` 为 1，正在执行的 ELF inode 对应清单。插件从内核看到的宿主 UID 为 root，同时两张虚拟卡仍可查询。该次受测 `isgd` 组件 SHA-256 为 `bd6a0c4882d908d3df2abaaeec8a18263aba847be1cea47fc5343b2f44da4923`。

实现组在 Rocky 8 构建机的实际 systemd 239 上复验了另一种挂载方式。`/run` 和 `/sys` 使用专用临时文件系统，仅映入获准的 ELF 与 socket。固定非特权账号完成来源列举、样本读取、显示端的 42 mA 回执及会话关闭。该测试 unit 沿用构建机的运行域，未部署发行版的 `isg_plugin_t` 插件域。

## NVML 与内核边界

产品源码及打包清单中未发现自有内核模块、DKMS、内核模块加载器、原始 I/O 指令或 `/dev/mem`、`/dev/port` 访问。真实 GPU 后端只按 SONAME 打开 `libnvidia-ml.so.1`，使用 `RTLD_LOCAL | RTLD_NOW`，按公开 ABI 解析函数。系统搜索路径、驱动安装及真实设备授权由主机管理员负责。审计检查的 GNU `isgd`、`isgctl` 和 `isg-sim` 的 ELF `DT_NEEDED` 仅列出系统运行库、数学库或动态装载器。udev 规则仅标记可枚举 PCI 显示设备。[NVML 加载](../../crates/isg-nvml-loader/src/lib.rs) · [NVIDIA NVML 参考](https://docs.nvidia.com/deploy/nvml-api/latest/nvml-api-reference.html) · [udev 规则](../../packaging/udev/70-isg.rules)

## systemd 服务与 SELinux

真实后端 unit 以 root 运行，将能力边界限为 `CAP_SYS_ADMIN`，设备策略限定 NVIDIA frontend 字符设备，并限制地址族到 `AF_UNIX`、只读系统卷和内核模块操作。模拟模式的 drop-in 清空能力和额外设备规则，设备进程也使用私有设备视图。SELinux 策略区分控制服务、模拟器和插件，分别标记配置、运行 socket、锁和状态。EL8 对继承的通知端点额外授予从 `isg_sim_t` 到 `kernel_t` 的报文发送，包括相应运行路径的 DAC 和标签约束。[控制单元](../../packaging/systemd/isgd.service) · [模拟单元](../../packaging/systemd/isg-sim.service) · [模拟模式](../../packaging/systemd/sim.conf) · [类型策略](../../packaging/selinux/isg.te)

## 验证边界

测试使用独立的合成设备。实机 NVIDIA 驱动、GPU 和数字电源、生产 NSS 的目录服务、第三方提供者与实体测量值仍需在对应主机签收。存储测试实际执行了独立进程竞争、重开和权限恢复，未对物理介质断电或注入 `fsync` 故障。管理员拥有的系统库、安装的 unit 与已授予控制权限的账号处于信任边界之内。长时运行的状态与设备操作历史受可用磁盘空间约束。

