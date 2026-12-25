# v0.4 计算工作进程的打包与验收

核心包 `isg` 安装控制服务、命令行、模拟器和独立的计算工作进程。桌面包 `isg-gui` 继续依赖同版本核心包。两个原生软件包共用五个在 Rocky Linux 8 x86_64 上构建的发布 ELF。校验清单、ABI 检查和双构建逐字节比较均包含工作进程。[构建与包测试](../scripts/README.md)

| 文件或端点 | 用途 |
| --- | --- |
| `/usr/sbin/isgd` | 对公共请求鉴权，选择设备和运行实例，记录结果并监督清理 |
| `/usr/libexec/isg/isg-compute-worker` | 在一个私有连接内处理一个独立计算任务 |
| `isg-compute.socket` | 由控制器请求启动。每个接受的连接激活一个 `isg-compute@.service` 实例 |
| `/run/isg-compute/worker.sock` | 父目录归 root 所有，权限为 0700。套接字归 root 所有，权限为 0600 |
| `/run/isg/isgd.sock` | CLI 和 GUI 使用的公共控制端点。启动和取消任务沿用控制器写授权 |

## 设备与运行依赖

硬件计算实例使用专用系统账户 `isg-compute`，主组为 `isg-compute`，通过 `render` 组访问主机已授权的 DRM 渲染节点。模板清空 Linux capabilities，启用 `NoNewPrivileges`、独立设备和网络命名空间、只读系统目录和设备 cgroup 白名单。模板使用 `TemporaryFileSystem=/run:ro`（仅按需只读绑定 `BindReadOnlyPaths=-/run/udev/data` 供 DRM 枚举读取 udev 设备库），并在其上通过 `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus` 独立屏蔽四个套接字目录（正式发布提交 `d1ff6b9` 引入）：宿主套接字的只读视图仍允许 `connect()`，独立屏蔽可确保工作进程仅通过继承的 fd 3 通信。每个设备路径单独同时列入挂载和访问规则。当前默认范围是 `/dev/dri/renderD128` 至 `renderD191`。对没有可用渲染节点或需要其他控制节点的驱动，硬件工作负载应报告不可用。安装不修改主机 GPU 节点的属组或权限。

工作进程在硬件路径按需加载系统 Vulkan loader 和适配设备的 ICD。核心包的 ELF 装载检查与软件包依赖检查均可在没有 Vulkan 的主机上执行。观察数据和模拟模式可独立使用。EL 的 targeted 策略在 EL8 原生编译。它为硬件工作进程分配 `isg_compute_t`，为控制器通过私有标准输入输出通道启动的模拟工作进程分配 `isg_compute_sim_t`。在 Rocky 8 上，主节点和渲染节点均使用 `dri_device_t` 标签，区别由 systemd 的逐路径设备挂载与 cgroup 规则实施。

## 发布件和安装态检查

在准备好的 Rocky 8 构建环境生成发布目录，再以该目录为输入构建 RPM 和 DEB。每个发行版的包管理器均应验证核心包与桌面包的同版本关系。工作进程留在核心包中，因此只安装服务时也能运行独立模拟任务。离线构建所需工具链、crate 缓存以及所有输出均放在工程盘。[RPM 构建](../packaging/rpm/build.sh) · [DEB 构建](../packaging/deb/build.sh)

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
