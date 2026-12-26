# v0.4 计算工作进程的打包与验收

核心包 `isg` 安装控制服务、命令行、模拟器和独立的计算工作进程。桌面包 `isg-gui` 继续依赖同版本核心包。两个原生软件包共用五个在 Rocky Linux 8 x86_64 上构建的发布 ELF。校验清单、ABI 检查和双构建逐字节比较均包含工作进程。[构建与包测试](../scripts/README.md)

| 文件或端点 | 用途 |
| --- | --- |
| `/usr/sbin/isgd` | 对公共请求鉴权，选择设备和运行实例，记录结果并监督清理 |
| `/usr/libexec/isg/isg-compute-worker` | 在一个私有连接内处理一个独立计算任务 |
| `isg-compute.socket` | 由控制器请求启动。每个接受的连接激活一个 `isg-compute@.service` 实例 |
| `/run/isg-compute/worker.sock` | 父目录归 root:root 所有，权限为 0700。套接字归 root:root 所有，权限为 0600 |
| `/run/isg/isgd.sock` | CLI 和 GUI 使用的公共控制端点。启动和取消任务沿用控制器写授权 |
| `/usr/share/isg/compute-video-group.conf` | 随核心包 `isg` 安装的可选 drop-in 模板（`0644`，默认绝不自动启用），仅供 `/dev/dri/renderD*` 属组为 `video` 的主机手工启用 |

## 设备与运行依赖

硬件计算实例使用专用系统账户 `isg-compute`，主组为 `isg-compute`，通过 `render` 组访问主机已授权的 DRM 渲染节点。模板清空 Linux capabilities，启用 `NoNewPrivileges`、独立设备和网络命名空间、只读系统目录、W^X 约束（`MemoryDenyWriteExecute=yes`）和设备 cgroup 白名单。模板使用 `TemporaryFileSystem=/run:ro`（仅按需只读绑定 `BindReadOnlyPaths=-/run/udev/data` 供 DRM 枚举读取 udev 设备库），并在其上通过 `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus` 独立屏蔽四个套接字目录（正式发布提交 `d1ff6b9` 引入）：宿主套接字的只读视图仍允许 `connect()`，独立屏蔽可确保工作进程仅通过继承的 fd 3 通信。模板同时在环境变量中设置 `MESA_SHADER_CACHE_DISABLE=true` 与 `__GL_SHADER_DISK_CACHE=0`（避免 Vulkan ICD 探测阶段尝试写入 `/tmp` 缓存目录），并开启 `MemoryAccounting=yes`、`TasksAccounting=yes` 与 `CPUAccounting=yes`（零风险 cgroup 记账准备项，兼容 EL8 systemd 239 及 cgroup v1/v2；硬性 `MemoryHigh`/`MemoryMax`/`MemorySwapMax`/`TasksMax`/`CPUQuota`/`LimitNOFILE` 上限仍待实卡峰值遥测标定后再启用）。每个设备路径单独同时列入挂载和访问规则，当前默认范围是 `/dev/dri/renderD128` 至 `renderD191`。对没有可用渲染节点或需要其他控制节点的驱动（如默认沙箱下的专有 NVIDIA Vulkan ICD），硬件工作负载报告不可用。安装不修改主机 GPU 节点的属组或权限。

### `render` 与 `video` 组兼容（可选 drop-in）

核心包 `isg` 附带模板 `/usr/share/isg/compute-video-group.conf`（权限 `0644`，不拆分新包、不引入额外图形或 ACL 依赖，且不由 `isg-gui` 拥有；降级回 `v0.4.0`／`v0.3.0` 或卸载时由包管理器自动移除）。该模板仅含 `[Service]` 与 `SupplementaryGroups=video`，默认**绝不自动启用**。仅当宿主机 udev 将 `/dev/dri/renderD*` 设为 `root:video` 时，由管理员手工复制到 `/etc/systemd/system/isg-compute@.service.d/video-group.conf` 并执行 `systemctl daemon-reload`（systemd 239/249/252/255/257 均将其追加到基础 `SupplementaryGroups=render` 之后）。**严禁**执行 `usermod -aG video isg-compute` 将 `video` 写入 `/etc/group`：RPM `%pre`、DEB `postinst` 与安装态核验脚本均会拒绝该变更。启用 drop-in 后，`PrivateDevices=yes`、`DevicePolicy=closed`、字面 `renderD128..191` 规则、只读 `/sys` 与 SELinux `isg_compute_t` 仍保持 `/dev/dri/card0`、`/dev/video0` 与 `/dev/fb0` 对工作进程不可见；管理员需改用 `python3 -B scripts/test-installed-compute.py --allow-video-group` 验证（默认不带该参数时仍严格要求 `{isg-compute, render}`）。[模板源文件](../packaging/systemd/compute-video-group.conf) · [安装态计算核验](../scripts/test-installed-compute.py)

### SELinux 策略（`isg.te` `1.3`）与账户／udev 卫生

工作进程在硬件路径按需加载系统 Vulkan loader 和适配设备的 ICD。核心包的 ELF 装载检查与软件包依赖检查均可在没有 Vulkan 的主机上执行。观察数据和模拟模式可独立使用。EL 的 targeted 策略（`module isg 1.3;`）在 EL8 上以原生 `checkmodule -M -m` 原始 TE 语法编译：为硬件工作进程分配 `isg_compute_t`，为控制器通过私有标准输入输出通道启动的模拟工作进程分配 `isg_compute_sim_t`。在 Rocky 8 上，主节点和渲染节点均使用 `dri_device_t` 标签，区别由 systemd 的逐路径设备挂载与 cgroup 规则实施。`isg.te` `1.3` 的三项无条件加固更新为：

1. **`RefUnit` 权限闭环**：`allow isgd_t isg_compute_unit_t:service { start status stop };`（PID 1 对 `Manager.RefUnit` 校验 `service:start`、对 `UnrefUnit`/`StopUnit` 校验 `service:stop`，确保 `CollectMode=inactive-or-failed` 模板实例在工作进程快速退出后仍保留 `ExecMainCode`/`ExecMainStatus`/`Result`；绕过套接字激活的直接 `StartUnit` 在 `isg-compute-worker` 的 `LISTEN_FDS=1`／`SO_PEERCRED` 校验中 fail-closed；`reload`/`enable`/`disable` 及 `isg_compute_unit_t:file` 的 `open`/`read`/`write` 保持显式拒绝）。
2. **`/etc` 只读符号链接**：`allow isg_compute_t { etc_t usr_t sysfs_t udev_var_run_t }:lnk_file { getattr read };`，允许只读跟随 `/etc/vulkan/icd.d/*.json`、`/etc/drirc` 或 `/etc/localtime` 等符号链接，同时继续拒绝 `etc_t:file` 写入。
3. **命名空间挂载点显式授权**：在 `class dir` 与 `allow init_t isg_service_runtime:dir` 补充 `mounton`，避免 Rocky 8/9/10 上 `TemporaryFileSystem=/run:ro` 与 `InaccessiblePaths` 隐式依赖发行版基础策略；`packaging/selinux/check-compute-policy.py` 同步在离线与 Enforcing 实机上核验 7 类目录（`var_run_t`、`isgd_runtime_t`、`isg_compute_runtime_t`、`isg_sim_runtime_t`、`system_dbusd_var_run_t`、`udev_var_run_t`、`tmpfs_t`）的 `init_t` `mounton`、`isg_compute_t` 对 `device_t`/`etc_t`/`udev_var_run_t` 的只读 `:dir` 规则（共 114 条规则）、显式拒绝 `isg_compute_t`/`isg_compute_sim_t` 的 `execmem`，以及 `xserver_misc_device_t` 拒绝和 `dri_device_t` `allowxperm 0x6400-0x64ff` 不变量。

需要实卡基线证据的策略候选项（`isg_compute_tmp_t`、`proc_t`、`self:process setsched`、`SystemCallFilter=kcmp` 以及可选的专有 NVIDIA `isg_nvidia_compute.pp`／`isg_compute_nv_t`）不在基础 `isg.te` `1.3` 中启用。[策略源文件](../packaging/selinux/isg.te) · [策略核验](../packaging/selinux/check-compute-policy.py)

RPM `%pre`（`packaging/rpm/isg.spec`）与 DEB `postinst`（`packaging/deb/postinst`）现已对齐同一套本地账户卫生标准：RPM 继续仅声明 `Requires(pre): shadow-utils, glibc-common, coreutils`（不引入独立的 `passwd` 或 `gawk` 包依赖，以兼容移除独立 `passwd` 包的 EL10／UBI 10），采用纯 POSIX `LC_ALL=C` 脚本完成非零互斥 GID 校验、`getent group "$gid"` 反查、`getent -s files` 本地来源核对（对 `isg-compute` 要求与本地 `files` 逐字一致）、基于文件重定向的 `/etc/group` 重复 GID 与 `/etc/passwd` 重复 UID 扫描、非登录 shell 校验、密码锁定双检（`/etc/passwd` 第 2 域为 `x` 且本地 `files` shadow 第 2 域以 `!` 或 `*` 开头，存在 `/usr/bin/passwd` 时追加校验 `passwd -S` 为 `LK` 或 `L`、拒绝 `P`/`PS`/`NP`），以及严格 `{isg-compute, render}` 补充组集合检查。Rocky 8/9/10 容器通过 `scripts/test-rpm-pre-hygiene.sh` 执行负向变异验证，Ubuntu 22.04/24.04/26.04 对应通过 `scripts/test-deb-postinst-hygiene.sh`（从 DEB 提取 `DEBIAN/postinst` 测试 `configure_identity()` 并在 `EXIT` 时恢复 `/etc/{passwd,group,shadow,gshadow}`）完成对称负向验证。`packaging/udev/70-isg.rules` 同步覆盖 NVIDIA（`0x10de`）与 AMD（`0x1002`）的显示及处理加速器 PCI 类（`0x03*|0x12*`），仅设置 `ENV{ISG_GPU_CANDIDATE}="1"` 而不改动任何 PCI 设备权限，原有被动 HID 规则保持不变。[RPM 规格](../packaging/rpm/isg.spec) · [DEB postinst](../packaging/deb/postinst) · [RPM 卫生测试](../scripts/test-rpm-pre-hygiene.sh) · [DEB 卫生测试](../scripts/test-deb-postinst-hygiene.sh) · [udev 规则](../packaging/udev/70-isg.rules)

## 发布件和安装态检查

在准备好的 Rocky 8 构建环境生成发布目录，再以该目录为输入构建 RPM 和 DEB。每个发行版的包管理器均应验证核心包与桌面包的同版本关系。工作进程留在核心包中，因此只安装服务时也能运行独立模拟任务。离线构建所需工具链、crate 缓存以及所有输出均放在工程盘。RPM `%check` 与 DEB 构建脚本均执行 systemd 单元、udev 规则与桌面安装根目录（`packaging/desktop/check.py --installed-root`）静态门禁；CI（`.github/workflows/linux.yml`）同时覆盖全部三项静态门禁、对应变异测试套件（`tests/test_check_*.py`、`tests/test_installed_compute_unit.py`、`tests/test_package_split_and_archive.py`、`tests/test_release_checks.py`、`tests/test_rehearse_release.py`）、`udevadm verify`、并行 `msrv`（Rust `1.89.0`）兼容性检查、7 项 Mesa Lavapipe `isg-compute-worker` 软件计算回归测试、Ubuntu 24.04 实机 `--allow-video-group` drop-in 往返测试，以及 `assets` 作业对最终构建产物的 `scripts/rehearse-release.py --preflight --candidate-sha256` 双基线（`0.4.0` 与 `0.3.0`）预检：[RPM 构建](../packaging/rpm/build.sh) · [DEB 构建](../packaging/deb/build.sh) · [实卡回执校验门禁](../scripts/check-physical-gpu-receipt.py)

- **`scripts/check-systemd-units.py`**（RPM `%check`、DEB 构建脚本、包生命周期测试 `scripts/test-package.sh` 及 CI；CI 另运行 `tests/test_check_systemd_units.py`）：按 systemd 列表重置语义校验 `isg-compute@.service`、`isg-compute.socket` 与 `--video-dropin` 传入的 `compute-video-group.conf`，守卫 `InaccessiblePaths` 四项 `-` 前缀目录、`TemporaryFileSystem=/run:ro`、`PrivateNetwork=yes`、`__GL_SHADER_DISK_CACHE=0`、三项 `*Accounting=yes`、`MemoryDenyWriteExecute=yes`、12 项标量加固项（`Restart=no`、`LimitCORE=0`、`ProtectKernelModules`、`ProtectKernelTunables`、`ProtectControlGroups`、`RestrictNamespaces`、`RestrictRealtime`、`RestrictSUIDSGID`、`LockPersonality`、`SystemCallArchitectures`、`SystemCallErrorNumber`、`ReadOnlyPaths=/sys`）、纯 `renderD128..191` 设备白名单、`~@debug` 顺序、套接字 `0700`/`0600` 权限、`--check-quotas` 配额解析器，以及 `compute-video-group.conf` 仅含 `SupplementaryGroups=video`。[单元静态门禁](../scripts/check-systemd-units.py)
- **`scripts/check-udev-rules.py`**（RPM `%check`、DEB 构建脚本与 CI；CI 另运行 `tests/test_check_udev_rules.py` 与 `udevadm verify`）：按合成 PCI 矩阵核验 `(0x10de|0x1002)` 与 `(0x03*|0x12*)` 命中、Intel／音频／USB 不命中、PCI 规则无 `MODE`/`OWNER`/`GROUP`/`TAG+="uaccess"`，并确认被动 HID 规则完整且同样禁止 `RUN` 与 `GROUP`。[udev 静态门禁](../scripts/check-udev-rules.py)
- **`scripts/check-shader.py`**（CI 专用，带 `--require-compiler` 与 `tests/test_check_shader.py`）：核对 `stress.comp` 与嵌入 `stress.spv` 的固定 SHA-256、SPIR-V 魔数与词对齐及零调试／路径泄漏 opcode，并在工具可用或传入 `--require-compiler` 时运行 `spirv-val` 与 `glslangValidator` 重编校验。[着色器完整性检查](../scripts/check-shader.py)

安装态核验脚本 `scripts/test-installed-compute.py` 同步覆盖：活动工作进程 `/proc/<pid>/mountinfo` 与 `ns/{mnt,net}` 命名空间隔离核查、扩展的隐匿节点检查（新增 `dev/dri/card0`、`dev/video0`、`dev/fb0`）、`RefUnit` 退后状态保留校验（Check A）与直接 `StartUnit` fail-closed 校验（Check B），以及可选 `--allow-video-group`。在 `--systemd`／`--enforcing` 生命周期测试中，`scripts/test-package.sh` 与 `scripts/rehearse-v04.py`（及参数化入口 `scripts/rehearse-release.py`）还会核对已安装单元与 `/usr/share/isg/compute-video-group.conf` 的逐字节一致性（及降级／卸载后的清理），并支持通过 `ISG_INSTALLED_SCOPE_TEST_BIN` 执行 `isgd` 原生 `packaged_scope_confirms_clean_exit_without_dispatching_gpu_work` 集成测试。

专门的 Vulkan 软件路径需在有 CPU Vulkan ICD 的 Linux 测试机上以普通用户运行。该路径提交计算、等待完成并比对读回的数据，结果属于软件 ICD 验证。硬件验收另需有对应 GPU、渲染节点和驱动的主机。

```sh
"$ISG_BINDIR/isg-compute-worker" --self-check-vulkan-software
```

Rocky Linux 8.10 的发行版 Mesa 软件 ICD 需要显式启用。下面两个变量仅传给本次软件 QA 命令。验收要求在可用的 CPU Vulkan ICD 上实际完成两种计算并通过读回比对。缺少 loader、ICD 或有效计算结果时，记录该项未通过。

```sh
RH_SW_VULKAN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
    "$ISG_BINDIR/isg-compute-worker" --self-check-vulkan-software
```

本地预演的四种目标为 Rocky Linux 8、9、10 和 Ubuntu 24.04。生命周期检查先安装正式 v0.3.0 核心包与桌面包，升级到正式 v0.4.0 核心包与桌面包，再降回原 v0.3.0 发行包。检查覆盖已有配置和模拟状态、活动服务、旧版提供者入口、工作进程和注册单元清理，以及重新安装后的专用 UID/GID。其中 Rocky Linux 8、9、10 以 `--enforcing` 运行，使用宿主实际策略、内核审计记录和进程安全上下文；Ubuntu 24.04 以 `--systemd` 运行（不在脚本内启用 `--enforcing` 或 `auditd` 门禁）。用于核对旧发行文件的 v0.3.0 `SHA256SUMS` 自身 SHA-256 为 `90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`。[生命周期入口](../scripts/test-package.sh)

在运行中的主机降级，先按站点服务策略停止 `isg-compute.socket`，确认所有 `isg-compute@*.service` 实例已退出，再调用包管理器。任一步未成功就应在包事务开始前停下。隔离事务试验中，Rocky 8 的 RPM 4.14 会在已装包的 `%triggerprein` 返回失败后继续运行旧包的安装脚本。Ubuntu 24.04 的 dpkg 在站点拒绝停止活动监听器时，可以转调已发行 v0.3 的 `prerm failed-upgrade` 并继续降级。

在源码根目录运行 `python3 -B scripts/rehearse-v04.py --plan` 可查看各目标命令。提供 v0.4.0 发布目录、RPM 和 DEB 目录及正式 v0.3.0 发行件目录后，可在启动来宾前运行离线预检。`--release-dir` 所需的五个发布 ELF、`BUILD-INFO` 与 6 行 `SHA256SUMS` 不在 GitHub Release 附件中，必须取自 `d1ff6b9` 对应 Actions 产物 `rocky8-release-and-rpm`，或在 Rocky Linux 8 上按 `d1ff6b9` 精确复现构建。执行 `--run` 前，务必先对照正式 v0.4.0 `SHA256SUMS` 核验暂存的 RPM 和 DEB 整包 SHA-256，防止混入修复前包件。独立 v0.4 集成检查使用本机根账户拥有的 v0.4.0 发布 ELF 目录和从已核对旧包提取的 v0.3.0 客户端。[预演入口](../scripts/rehearse-v04.py) · [四机最终资产复验手册](V04-FOUR-MACHINE-REVERIFICATION.md)

针对未发布的 `v0.5.0` 预发布候选包，工作区新增参数化演练脚本 `scripts/rehearse-release.py`（默认执行 `v0.4.0 -> 0.5.0 -> v0.4.0`，支持通过 `--baseline-version 0.3.0` 覆盖 `v0.3.0 -> 0.5.0 -> v0.3.0`、通过 `--candidate-sha256 <PATH>` 校验暂存候选包清单，并在 `--run` 中预检 DEB 内的 `isg-compute@.service` 与 `usr/share/isg/compute-video-group.conf`）与参数化审计入口 `scripts/test-package-audit.py`（`--candidate-version`／`--baseline-version`）；同时 `scripts/check-package-split.py` 对 `>= 0.5` 候选包额外校验 `/usr/share/isg/compute-video-group.conf` 仅归属核心包 `isg`。需注意 `0.5.0 -> 0.4.0` 回退不会触发 RPM `%triggerprein -- isg < 0.4.0` 或 DEB `prerm` `lt '0.4.0~'`，计算套接字与单元保持存活而仅移除 `compute-video-group.conf`；降级至 `< 0.4.0`（如 `0.3.0`）则继续遵循上文的先停机再降级流程。完整命令与发布前阻塞检查清单见[0.5 预发布说明](V05-PRERELEASE-NOTES.md)。
