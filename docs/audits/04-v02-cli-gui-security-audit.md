# ISG 0.2 CLI 与 GUI 权限审计

修订后的发行包在 Rocky Linux 8、9、10 的 Enforcing 系统上均完成了普通账户的监控和管理实窗验收。Rocky 10 首轮发现的守护进程入口标签错误已修复。六个最终窗口的运行区间内均无整机 AVC 或 USER_AVC。

修订后的 `isg-0.2.0-1.el8.x86_64.rpm` 和 `isg-gui-0.2.0-1.el8.x86_64.rpm` 已从同一校验过的发行归档独立计算 SHA-256。发布程序附带的 Rust 编译输入摘要为 `9d29429fff3183365e3ab3c03851deaeec8b1d39390c91960f3167ae14674bcb`。[发行件检验入口](../../scripts/check-elf.sh)

| 工件 | SHA-256 |
| --- | --- |
| 修订后的 0.2.0 核心 RPM | `dd6887304e556ba936e6756f067a1b2a73408beb6c17453c8beb2c3398bd89d1` |
| 修订后的 0.2.0 桌面 RPM | `9ad24be42fefc69d432a15d20600d806e8b5e432effb4422a46fc77d34e68864` |
| 桌面 ELF | `079a9cf03cc9783f11fca0f2c549cc60b355f0b84003a4a947d0e6ed355220dc` |
| 本轮升级使用的 0.1.0 核心 RPM | `343ffb388a8e6f62fcf07dd071369591cf017285c92a3a453e25c93070119eb3` |

## 已安装的 GUI 与受限服务

下表使用验收源码快照 `0dc83f3fe7bc8ed4094171974613e5a6f3216732dabe725c3915ad85427d2f6c`。Rocky 8 记录由发行版验收组提供并经原始回执复核，Rocky 9 和 10 由本次安全审计直接运行。每个窗口都以普通账户启动，连接已安装的系统端点，接收到 `isgd --sim` 的设备身份并回读实际帧缓冲。每台的两角色分别为 `monitor` 和 `administrator`，窗口写权分别为 false 和 true，两个窗口都未启用 `--readonly`。三台均核对 `isgd_t`、`isg_sim_t` 服务域和桌面程序的 `bin_t` 文件标签。[安装验收](../../scripts/test-package.sh) · [窗口与标签检验](../../packaging/selinux/check-client.sh)

| 修订 RPM 的 Enforcing 整机 | 两个窗口各自的回执 | 整机审计区间，2026-12-07 UTC | AVC、USER_AVC |
| --- | --- | --- | --- |
| Rocky 8.10，内核 4.18.0-553.el8_10，Xvfb/X11 | 各 48 帧，1200×800，Glow、llvmpipe LLVM 17.0.6（128 位） | 23:21:55–23:22:35 | 0 |
| Rocky 9.9，内核 5.14.0-741.22.1.el9_9，Xvfb/X11 | 各 48 帧，1200×800，Glow、llvmpipe LLVM 22.1.8（256 位） | 23:18:52–23:19:50 | 0 |
| Rocky 10.3，内核 6.12.0-264.16.1.el10_3，Mutter 原生 Wayland | 各 48 帧，1272×768，Glow、llvmpipe LLVM 22.1.8（256 位） | 23:19:03–23:20:22 | 0 |

每个回执的 `connected` 和 `sim_mode` 均为 true，选卡为 `0000:21:00.0`，模拟 UUID 为 `GPU-00000000-0000-4000-8000-00000000000a`。已安装服务与独立模拟器枚举到相同的两张卡。模拟模式两条 unit 的实际进程均为 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd=0`。两个普通账户都可读公开套接字，直接打开私有模拟端点均被拒。[服务与模拟器核对](../../scripts/test-package.sh) · [普通账户检验](../../packaging/selinux/check-client.sh)

表中的区间从第一个图形会话打开前一直覆盖到第二个图形会话关闭后，以来宾 PAM 日志定界。整机查询包括所有程序名、PID 和域，结果均为 `<no matches>`，`ausearch` 返回 1。三台的 auditd 均为 active，内核审计 `enabled=1`、`lost=0`。本表覆盖虚拟 GPU 与软件渲染，已注册的完整 RHEL、新登录域组合、物理 GPU、驱动和电源按各自环境验收。[SELinux 验收入口](../../packaging/selinux/check-client.sh) · [硬件验收表](../HARDWARE-ACCEPTANCE.md)

## 进程身份与桌面入口

`isg-gui` 的 Linux 入口首先读取真实及有效 UID、GID。只有真实 UID 非零、两个 UID 相同且两个 GID 相同才会解析选项、创建图标、启动 eframe 或连接守护进程。因此即使指定 `--help`，root 或身份不匹配的进程也会返回失败。该判断检查当前进程的身份，安装包另外约束可执行文件的权限位。加入 `isg-admin` 的普通用户可以启动 GUI，设备写权限由守护进程判定。[Linux 入口及身份测试](../../crates/isg-gui/src/main.rs) · [守护进程身份判定](../../crates/isgd/src/os.rs)

Desktop Entry 直接使用 `Exec=isg-gui`、`Terminal=false`。应用没有其他桌面动作、D-Bus 激活或特权启动器。GUI 的 IPC 工作者是同一进程内的线程，产品源码没有启动 `sudo`、`pkexec`、外部 shell 或控制服务的调用。图形后端从调用账户的会话取得 `DISPLAY` 或 `WAYLAND_DISPLAY`。显示环境不参与设备授权，守护进程通过独立的 systemd unit 启动。[桌面入口](../../packaging/desktop/isg-gui.desktop) · [入口资产检验](../../packaging/desktop/check.py) · [后台线程](../../crates/isg-gui/src/client/mod.rs) · [服务配置](../../packaging/systemd/isgd.service)

## 连接授权与重连

`isgd` 对每条新接入的 Unix 流读取内核 `SO_PEERCRED`。UID 0、主 GID 为 `isg-admin` 或 `SO_PEERGROUPS` 返回的附加组包含该 GID，才有写权限。附加组首次缓冲区容纳 32 项，内核返回 `ERANGE` 时按返回的长度再查询一次。查询失败、长度未对齐或超出内核组数上限时，附加组授权失败。服务以连接建立时的凭据派发每个请求。登录会话的组变更需要新的进程凭据和新连接。成功重载组配置时，守护进程会关闭旧客户端。[组查询](../../crates/isgd/src/os.rs) · [连接生命周期](../../crates/isgd/src/main.rs) · [RPC 派发](../../crates/isgd/src/ipc.rs)

`whoami` 只接受空参数，回报角色、`can_write` 和服务自身的模拟模式。旧协议中的变更以及新增的 `safeguard-ack` 和 `sim-scenario` 都由服务端在入队前检验写权，工作线程执行前再次检查。模拟场景还要求当前服务以模拟模式启动。CLI 直接发送同一公开协议的请求，每次调用新建连接。GUI 的 `--readonly` 进一步收窄这个桌面会话的权限。[旧协议分类](../../crates/isg-protocol/src/rpc.rs) · [桌面协议分类](../../crates/isg-protocol/src/desktop.rs) · [服务端回报](../../crates/isgd/src/desktop.rs) · [场景入口](../../crates/isgd/src/scenario.rs) · [CLI 传输](../../crates/isgctl/src/client.rs)

GUI 的请求队列与实际传输都会解码方法及嵌套操作。调用者即使错误地将写入标成只读，实际方法仍须通过写权检查。传输在写前核对所选设备的 BDF、UUID 和代次。每次连接或重连先执行 `whoami`，角色与写标志不一致时关闭写入。断线或切卡清除待发队列及旧快照，迟到响应须匹配连接和选卡代次。已发出而未收到回执的写入保留结果未定提示，重连后不会自动重送。模拟场景的独立连接还核对对端 UID、GID、PID 与主连接相同，并重新查询角色。[状态模型](../../crates/isg-gui/src/state/mod.rs) · [请求分类](../../crates/isg-gui/src/state/request.rs) · [传输与重连](../../crates/isg-gui/src/client/transport.rs) · [套接字回归用例](../../crates/isg-gui/src/client/transport/tests.rs)

默认端点 `/run/isg/isgd.sock` 位于系统服务拥有的目录。显式指定 `--socket` 时，调用者选择提供数据的服务，主连接接受所选服务回报的身份。模拟场景的第二条连接另行比对同一服务进程。这一区别适用于用户自行启动的模拟实例。[套接字目录与属主检查](../../crates/isgd/src/os.rs) · [桌面传输](../../crates/isg-gui/src/client/transport.rs)

Rocky Linux 8 原生测试通过了权限降级后的两项重连回归。真实 Unix 套接字夹具在第一条管理员连接收到 `reset` 后断开，第二条连接改报监控身份。客户端刷新了第二代遥测，服务夹具只观察到一次 `reset`。另一项内存流夹具同时覆盖已发送、仍在排队及重连后新提交的写入，同一监控连接仍可读取风扇状态。场景副连接回报只读、旧回复跨选卡以及旧服务缺少 `whoami` 的独立回归也通过。[重连与副连接测试](../../crates/isg-gui/src/client/transport/tests.rs) · [状态回归](../../crates/isg-gui/src/state/tests.rs)

## 安装权限与 SELinux 策略

RPM 和 DEB 都将 GUI 程序安装为 `0755`，桌面入口、SVG 和 AppStream 元数据为 `0644`。桌面包装入图形依赖并精确依赖同版核心包。RPM 在核心包中注册优先级 200 的 targeted 策略模块，桌面包没有提权辅助程序或服务。DEB 构包使用 `--root-owner-group`，其载荷不含 EL 的策略模块。[RPM 配方](../../packaging/rpm/isg.spec) · [DEB 构包](../../packaging/deb/build.sh) · [拆包检验](../../scripts/check-package-split.py)

在 EL 的 targeted 策略上，`isgctl` 和 `isg-gui` 使用发行版的 `bin_t`，继承调用者域。模块仅为登录域访问公开端点授予目录搜索、公开套接字结点的 `getattr/write` 及对 `isgd_t` 的 `connectto`。套接字结点的 `write` 用于建立连接，设备变更仍须通过 RPC 权限检查。系统服务分别进入 `isgd_t`、`isg_sim_t`。私有模拟套接字位于服务专用目录。模拟 drop-in 清空设备授权与能力边界。硬件 unit 的 `CAP_SYS_ADMIN` 和 NVIDIA 设备访问属于守护进程。[策略及类型](../../packaging/selinux/isg.te) · [文件上下文](../../packaging/selinux/isg.fc) · [模拟服务限制](../../packaging/systemd/sim.conf)

### 首轮 Rocky 10 服务启动失败

首轮核心 RPM 的 SHA-256 为 `ffd189ec68678f8183509ba71d55924fafe9460ebed9f98c5564232c845f6f02`。Rocky 10.3 的 18 项进程测试全部通过，随后已安装的 `isg-sim.service` 正常启动，`isgd.service` 却在执行入口处返回 `203/EXEC`。2026-12-07 17:32:55 至 17:33:10 UTC，内核记录 12 条 `isgd_t` 对 `bin_t:file entrypoint` 的 AVC，均为 Enforcing 拒绝。此轮未产生 GUI 帧回执。[服务配置](../../packaging/systemd/isgd.service) · [Enforcing 包验收](../../scripts/test-package.sh)

该系统的 `/usr/sbin` 是实际目录，已装文件也确实位于 `/usr/sbin/isgd`。SELinux 的发行版路径替换表在匹配文件上下文时将 `/usr/sbin` 映射为 `/usr/bin`。首轮在包已安装后执行 `matchpathcon /usr/sbin/isgd` 和 `restorecon -n`，结果都保留通用的 `bin_t`。修订在文件上下文中将 `/usr/sbin/isgd` 和规范化的 `/usr/bin/isgd` 都映射到专用入口 `isgd_exec_t`，服务的类型强制规则继续要求该专用入口。[文件标签规则](../../packaging/selinux/isg.fc) · [服务入口规则](../../packaging/selinux/isg.te)

### 安装版身份与文件权限实测

在 Rocky 9 首轮安装时使用 `setpriv` 构造真实与有效身份，在执行桌面 ELF 前读取内核中的真实、有效及保存身份。首轮与修订发行归档中的四个 ELF 已逐字节核对一致。下表记录已安装程序的结果。[GUI 身份判断](../../crates/isg-gui/src/main.rs) · [Linux 组鉴别](../../crates/isgd/src/os.rs)

| 实际进程条件 | 实际结果 |
| --- | --- |
| UID 0，无显示环境且指定 `--help`，或指定不存在的 X11 与 Wayland 显示并请求一帧 | 两次均返回 1，仅输出身份拒绝诊断。 |
| 真实与有效 UID 为两个不同的普通 UID，真实普通 UID 且有效 UID 为 0，或真实 UID 为 0 且有效 UID 为普通用户 | 三次均返回 1，仅输出同一诊断。 |
| 普通 UID 一致、真实与有效 GID 不同 | 请求一帧返回 1。普通账户两个 UID、两个 GID 分别相同时，无显示环境可执行 `--help`，返回 0。 |
| 同一普通 UID 分别只持有管理员主组、只持有管理员附加组，或在 41 个附加组的最后一项持有管理员组 | 三个新连接的 `whoami` 均为 `administrator`、`can_write=true`。以该 UID 和普通主组清空附加组重新连接后，结果为 `monitor`、`can_write=false`。 |
| 在模拟模式下对同一 BDF 调用 `safeguard-ack` | 监控用户收到守护进程错误 `-32003`。管理组普通用户成功确认，返回 `acknowledged=true`。 |

实读的四个程序均是 `root:root 0755` 普通文件，桌面入口、SVG、AppStream 元数据均为 `root:root 0644`，七个文件均无 `security.capability` 属性。公开端点是 `0666 isgd_socket_t`，私有模拟目录为 `0700`，其中设备套接字为 `0600 isg_sim_runtime_t`，均属 root。程序入口的身份判断只使用真实与有效 UID/GID 四个值，文件能力和运行中的能力集有独立测量。[文件权限门禁](../../packaging/desktop/check.py) · [SELinux 客户端检查](../../packaging/selinux/check-client.sh)

修订 RPM 的 Rocky 9 与 10 上，分别在两个窗口处于渲染期间读取 `/proc`。四个进程都在 `unconfined_t` 登录域，真实、有效、保存及文件系统 UID 各自相同，四类 GID 也各自相同。两角色使用相同的普通主组，管理员另有 `isg-admin` 附加组。四进程的 `CapPrm`、`CapEff`、`CapAmb` 均为零。X11 进程使用 `DISPLAY`，原生 Wayland 进程只使用 `WAYLAND_DISPLAY`。四次读取直接子进程列表均为空。Rocky 9 首轮对两个窗口另外连续抽样 94 次及 81 次，未观察到桌面进程创建子进程。[显示与会话启动方式](../../packaging/selinux/check-client.sh) · [应用后台线程](../../crates/isg-gui/src/client/mod.rs)

### Ubuntu 24 的独立账户与只读会话

Ubuntu 24 的正式 DEB 在最小系统完成安装、升级及卸载。已安装的 `/usr/bin/isg-gui` 为 `0755 root:root`，UID 0 调用 `--help` 只输出身份拒绝诊断并返回 1。另一套 X11 实窗验收与该安装文件的 ELF 摘要相同。普通监控、普通管理员以及管理员加 `--readonly` 分别完成 48 个 1200×800 窗口帧回读，渲染器为 Glow、llvmpipe LLVM 20.1.2。前两者的窗口写权分别为 false、true。第三个窗口保留服务端回报的管理员身份，窗口的 `can_write` 为 false。[DEB 安装与升级测试](../../scripts/test-package.sh) · [GUI 只读判断](../../crates/isg-gui/src/state/mod.rs)

## 复验方法

在可丢弃的完整系统上，将 0.2.0 发行目录、核心 RPM、桌面 RPM 和 0.1.0 核心 RPM 的路径赋给下列变量。发行目录应含四个程序及校验表。X11 使用 Xvfb，原生 Wayland 将显示参数改为 `wayland`，通过带虚拟显示器的 Mutter 运行。两条路径均在普通测试账户下启动软件渲染器，公开系统套接字由已安装的模拟模式 `isgd` 服务提供。[软件包验收入口](../../scripts/test-package.sh) · [Enforcing 客户端验收](../../packaging/selinux/check-client.sh)

```bash
sudo env ISG_SELINUX_GUI_DISPLAY=x11 bash scripts/test-package.sh rpm \
  "$release_dir" "$core_rpm" "$gui_rpm" --upgrade-from "$previous_core_rpm" --enforcing
```

验收脚本核对两条服务的进程上下文、已安装文件标签、两名普通用户的 CLI 身份和私有端点拒绝，再检查每个 GUI 的回执。冒烟模式只计入已绘制、非单色且序号正确的实际窗口帧缓冲。脚本的 AVC 查询限定 `comm=isg-gui`。对整机复核时记录测试边界，以审计日志所在时区的日期和时间执行以下查询，并核对审计服务及内核丢失计数。[帧回读实现](../../crates/isg-gui/src/app.rs) · [客户端与审计检查](../../packaging/selinux/check-client.sh)

```bash
sudo env LC_ALL=C ausearch --input-logs --start "$start_date" "$start_time" \
  --end "$end_date" "$end_time" -m AVC,USER_AVC </dev/null
```

同机重复执行时，早期测试脚本会删掉模拟服务的临时配置文件，留下空的 `/run/systemd/system/isgd.service.d`，导致下一次预检中止。附加清理复验使用验收源码快照 `f945cf70fa0f98e62e73670a7c8bdb2d8b6335a3cccafcb65d2135dd1b90778b`。修订后的脚本独占创建该目录，正常收尾及退出清理共用同一删除函数。Rocky 9 用上表相同 SHA-256 的两个 RPM 再做了一次完整升级、双角色实窗、核心全新安装与卸载，脚本退出 0。随后独立检查该路径不存在，且没有遗留同名符号链接。此次两个 X11 窗口各回读 48 帧，23:29:54–23:31:10 UTC 整机 AVC、USER_AVC 均为零，内核审计丢失计数为零。[包测试与目录清理](../../scripts/test-package.sh)
