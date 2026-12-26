# Rocky Linux 与 RHEL 打包

在 Rocky Linux 8 x86_64 上打包。构建脚本核对五个 ELF 的源码摘要、SHA-256、CPU 与 glibc 要求。`rpmbuild` 用本机的 `checkmodule` 和 `semodule_package` 编译策略，逐字节比较安装树里的程序、四份 systemd unit、策略模块及模拟示例。生成 RPM 后，脚本检查核心包和桌面包的文件归属及依赖。构建主机还需要 rpm-build、redhat-rpm-config、bash、binutils、coreutils、diffutils、util-linux、python3 和 GNU tar。

```sh
out=$(realpath -m ../out/isg-rpm)
mkdir -p "$out/tmp"
export TMPDIR="$out/tmp"
bash scripts/verify-reproducible.sh "$out/release"
bash packaging/rpm/build.sh "$out/release" "$out/packages"
core="$out/packages/isg-0.5.0-1.el8.x86_64.rpm"
gui="$out/packages/isg-gui-0.5.0-1.el8.x86_64.rpm"
rpm -K --nosignature "$core" "$gui"
```

打包脚本可接受第三个参数指定上游版本，默认读取工作区版本。使用同一组发布文件、打包源码、EL8 工具链与 `SOURCE_DATE_EPOCH` 可以复核 RPM 的字节摘要。脚本默认使用 2026-12-07 00:00 UTC 的时间戳。EL9、EL10 的发行验收使用同一对 EL8 RPM。

## 安装与运行

```sh
dnf install "$core"
getent group isg-admin
id isg-compute
semodule -s targeted -lfull | awk '$1 == 200 && $2 == "isg"'
matchpathcon /usr/sbin/isgd /usr/bin/isg-sim /usr/libexec/isg/isg-compute-worker
systemctl start isgd.service
isgctl status
```

初装后由管理员选择何时启动。发行版应已加载目标驱动，启动时 `/proc/devices` 中的 `nvidia-frontend` 用于建立该服务的设备白名单。先由驱动和 udev 建立正确标记的设备，再启动或重新启动服务。普通登录用户可通过 `/run/isg/isgd.sock` 查询。需要控制权的账号加入 `isg-admin` 后重新登录，使新进程取得补充组。包升级按原有活动状态重新启动服务。卸载保留该组和 `/var/lib/isg`、`/var/lib/isg-sim` 中的状态。

从 0.3 或 0.4 升级无头安装时执行 `dnf upgrade "$core"`。已经安装桌面的主机执行 `dnf upgrade "$core" "$gui"`，图形包精确依赖相同架构、版本和发行号的核心包。核心包提供 `isgd`、`isgctl`、`isg-sim`、受限提供者入口、私有计算 worker、四份 systemd unit、默认不启用的可选 `/usr/share/isg/compute-video-group.conf` 模板、模拟示例、udev 规则及 SELinux 模块（`module isg 1.3;`）。两包各自将第三方许可说明安装在 `/usr/share/licenses/<包名>/`，省略可选文档时仍会安装许可。

`isgd.service` 连带启动 `isg-compute.socket`。监听目录 `/run/isg-compute` 为 root 所有、模式 0700，套接字 `worker.sock` 为 root:root、模式 0600。每次连接由 `isg-compute@.service` 启动一个 `/usr/libexec/isg/isg-compute-worker`。物理计算由 worker 在运行时加载系统 Vulkan loader 和对应设备的 ICD。核心包的强依赖和弱依赖均不引入图形栈。可用的设备与运行时决定能否提交实际负载。

安装时沿用已有的 `render` 组，缺失时创建系统组。计算账户 `isg-compute` 使用同名主组和禁止登录的 shell，unit 额外授予 `render` 组。已有账户必须使用独立的非零 UID。三个组 `isg-compute`、`render` 和 `isg-admin` 的 GID 均需非零且互异。账户已有的附加组仅允许 `render` 或自身主组。降级和卸载都保留这些身份，重装沿用原 UID/GID。卸载与降级只清理空的私有运行目录。

```sh
dnf install "$core" "$gui"
rpm -q --requires isg-gui
```

在普通账户的 X11 或 Wayland 会话中打开应用菜单中的 **ISG GPU Control**，也可运行 `isg-gui --readonly`。桌面包提供 `/usr/bin/isg-gui`、`isg-gui.desktop`、hicolor 可缩放图标及 AppStream 组件 `io.github.skywalkeramd.isg`。X11、Wayland、键盘映射与 OpenGL/EGL 客户端库由桌面包声明。实际渲染使用桌面系统提供的 OpenGL 驱动。公共 UBI 仓库只发布 RHEL 软件包的子集，验收时需核对依赖的实际提供者。[Red Hat UBI 仓库范围](https://access.redhat.com/kb/4238681)

保留上述显式安装的核心包时执行 `dnf remove isg-gui`。桌面包的安装与卸载均不会触发控制服务的重启。卸载整套程序可执行 `dnf remove isg-gui isg`。

硬件控制服务保留驱动管理调用所需的 `CAP_SYS_ADMIN`，以及在期限内终止已核验 worker 所需的 `CAP_KILL`。计算 worker 使用空的 capability 集合，设备 cgroup 和私有设备视图只开放允许的 DRM render 节点。策略沿用发行版为 NVIDIA 字符设备分配的 `xserver_misc_device_t`，并按 NVIDIA 的 `'F'` ioctl 类型授权。udev 规则为 NVIDIA（`0x10de`）与 AMD（`0x1002`）的显示及处理加速器 PCI 设备（`0x03*|0x12*`）增加库存属性 `ISG_GPU_CANDIDATE=1`，不修改设备权限。不同驱动、GPU 和外部传感器的实机控制与恢复需按硬件验收记录签收。[NVIDIA 内核权限检查](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/kernel-open/common/inc/nv-linux.h) · [NVIDIA ioctl 类型](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/kernel-open/common/inc/nv-ioctl-numbers.h) · [EL8 设备访问限制](https://redhat-plumbers.github.io/systemd-rhel8/systemd.resource-control.html) · [硬件验收](../../docs/HARDWARE-ACCEPTANCE.md)

### 从 0.5 / 0.4 降级至 0.3（及 0.5 回退至 0.4）

降级至 0.3 时，0.5 / 0.4 的 `%triggerprein -- isg < 0.4.0` 先关闭私有套接字、停止计算实例并核对 systemd 状态。随后 0.3 的 `%post` 安装旧策略，替换事务按原有活动状态重启管理服务。停止或查询失败时，触发器最多尝试三次。Rocky 8 的 RPM 4.14.3 会记录已安装包的前置触发器错误，并继续运行旧包的 `%post`。在运行中的主机上，可以用下面的管理员命令把成功停机设为调用 `dnf` 的前提。示例沿用上文的 `out`，其中 `v0.3.0` 目录存放已核验的旧包。

若从 `0.5.0` 回退至 `0.4.0`，由于目标版本不满足 `< 0.4.0`，`%triggerprein` 不会触发，计算套接字与模板单元保持存活；`0.4.0` 的 `%post` 恢复 SELinux `isg 1.2` 策略，包事务仅移除 `/usr/share/isg/compute-video-group.conf` 并按原有活动状态 `try-restart` 控制服务。如管理员此前手动启用过 `/etc/systemd/system/isg-compute@.service.d/video-group.conf`，不再需要时请手动移除该 drop-in 并执行 `systemctl daemon-reload`。

```sh
(
    set -eu
    systemctl stop isg-compute.socket
    systemctl stop 'isg-compute@*.service'
    remaining=$(systemctl list-units --no-legend --no-pager --plain \
        --state=activating,active,reloading,deactivating isg-compute.socket 'isg-compute@*.service')
    if [ -n "$remaining" ]; then
        printf '%s\n' "$remaining" >&2
        exit 1
    fi
    set -- "$out/v0.3.0/isg-0.3.0-1.el8.x86_64.rpm"
    if rpm -q isg-gui >/dev/null; then
        set -- "$@" "$out/v0.3.0/isg-gui-0.3.0-1.el8.x86_64.rpm"
    fi
    dnf downgrade "$@"
)
```

## 用 systemd 运行模拟设备

已安装文档的主机可以先用 `bash /usr/share/doc/isg/examples/sim-v04.sh` 运行独立示例。它需要 Python 3，以及 root 或持有 `isg-admin` 补充组的登录账户。示例在临时目录启动自己的模拟器和控制服务，展示两家 GPU 的遥测、已完成和已取消的负载，并校验模拟设备设置。脚本安装模式为 0644。

变更后端前先停止当前的 `isgd.service`，让 `ExecStopPost` 用原有后端、状态目录和所有权记录完成恢复。模拟器报告就绪后 systemd 才启动控制服务。`/usr/share/isg/sim.conf` 在省略文档的最小安装中也可使用。安装文档时，原路径 `/usr/share/doc/isg/sim.conf` 仍提供同一份模板。

```sh
systemctl stop isgd.service
install -d -m 0755 /etc/systemd/system/isgd.service.d
install -m 0644 /usr/share/isg/sim.conf /etc/systemd/system/isgd.service.d/sim.conf
systemctl daemon-reload
systemctl start isgd.service
isgctl --json probe-caps
isg-sim inspect --socket /run/isg-sim/device.sock
ps -eZ | grep -E 'isgd_t|isg_sim_t'
```

模拟控制记录位于 `/var/lib/isg/simulator`，虚拟设备状态在 `/var/lib/isg-sim`。模拟设备接入口限制为 root，测试人员可在停止控制服务后继续独立观察虚拟设备。切回硬件时，先停止 `isgd.service`，再停止 `isg-sim.service`，移除上面安装的 `sim.conf`，运行 `systemctl daemon-reload` 后启动硬件服务。

## 独立编译策略

```sh
sh packaging/selinux/build.sh "$out/policy"
semodule -s targeted -X 200 -i "$out/policy/isg.pp"
restorecon -v /usr/sbin/isgd /usr/bin/isg-sim /usr/libexec/isg/isg-compute-worker
restorecon -v /usr/lib/systemd/system/isg-compute@.service /usr/lib/systemd/system/isg-compute.socket
restorecon -Rv /var/lib/isg /var/lib/isg-sim
```

在已安装 `selinux-policy-targeted` 的测试 chroot 中，`semodule -n -s targeted -X 200 -i "$out/policy/isg.pp"` 只更新 chroot 的策略存储。Enforcing 验收在完整系统中检查运行中的 `isgd_t` 和 `isg_sim_t`。普通桌面客户端沿用登录域，连接时需要搜索 `/run/isg`、写入 `isgd_socket_t` 的套接字节点和连接 `isgd_t` 的 Unix 流套接字。服务端用此次连接的内核凭据区分监控与管理身份。`isg_connect(domain)` 接口可供独立受限客户端域接入同一 RPC。

在可丢弃的 SELinux Enforcing 整机上，把已核验的 0.3（或 0.4）RPM 放在下面指定的位置，使用管理员账户运行 0.3（或 0.4）→ 0.5 → 0.3（或 0.4）和移除验收（将 `--upgrade-from`／`--upgrade-from-gui` 换为 `$out/v0.4.0/isg-0.4.0-1.el8.x86_64.rpm` 与同版 GUI 包即可演练 `0.4 → 0.5 → 0.4`）。

```sh
bash scripts/test-package.sh rpm "$out/release" "$core" "$gui" \
  --upgrade-from "$out/v0.3.0/isg-0.3.0-1.el8.x86_64.rpm" \
  --upgrade-from-gui "$out/v0.3.0/isg-gui-0.3.0-1.el8.x86_64.rpm" --enforcing
```

单独复核连接权限时，先安装两包并按上节启动模拟后端。运行 `bash packaging/selinux/check-client.sh MONITOR_ACCOUNT ADMIN_ACCOUNT`，两个参数分别为普通监控账户、已加入 `isg-admin` 的普通账户。脚本输出实际安全上下文，验证公共连接的两种身份，并检查两个账户直接访问私有模拟套接字时均收到权限错误。

## 可选的受限提供者

管理员为选定的提供者安装独立 uid、gid、root 所有的绑定清单和静态 `isg-plugin-<provider>.service`，在控制服务的受信配置中指定 `--plugin-manifest`。EL 策略为 `/etc/systemd/system` 或 `/usr/lib/systemd/system` 中相应 unit 分配 `isg_plugin_unit_t`。只有这些服务可由控制守护进程启停。安装的可执行文件使用 `/usr/libexec/isg/plugins/<provider>`，经 `restorecon` 后标记为 `isg_plugin_exec_t`。静态 unit 的 `SELinuxContext=system_u:system_r:isg_plugin_t:s0` 选择独立的受限域。使用其他路径时需为该可执行文件设置相同的持久标签。提供者通过 UID 专属 ACL 接入 `/run/isg/plugin-<provider>/provider.sock`。[提供者握手与权限契约](../../docs/discovery/deep/12-plugin-interface-contract.md)

核心包自带 `/usr/libexec/isg/plugins/isgctl`，通过 `plugin serve` 启动内置只读提供者。它与 `/usr/bin/isgctl` 来自同一份发布 ELF，两个独立 inode 分别承载服务入口和普通客户端标签。绑定 JSON、离线帧文件放在 `/etc/isg/plugin-input/<provider>/`。该目录使用 root 与提供者专用主组、模式 0750，文件模式 0640。部署输入文件后执行 `restorecon -R /etc/isg/plugin-input`。每个套接字的 `isg_plugin_socket_t` 标签、目录 ACL、受管 PID、UID 和 GID 共同限定该会话。

物理绑定由管理员 udev 规则精确匹配设备。内核字符设备应为 `isg_plugin_hid_device_t`、root 与提供者专用主组、模式 0440；unit 使用对应节点的只读绑定和 `DeviceAllow=/dev/hidrawN r`。SELinux 为此类型授予 `getattr open read`。私有挂载视图只将该设备的 `uevent` 与 `report_descriptor` 文件映入已批准的目录。需要主动查询的设备会报告不支持。合成捕获的回放可验证插件传输和告警，物理设备的身份与输入报告需在所绑定的设备上另行验收。
