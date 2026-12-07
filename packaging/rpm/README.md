# Rocky Linux 与 RHEL 打包

在 Rocky Linux 8 的 x86_64 环境构建公共发布件。RPM 会核对三个 ELF 的构建记录、SHA-256、CPU 与 glibc 要求，并在打包完成前逐一比较安装文件与输入文件。构建主机需要 rpm-build、bash、binutils、coreutils、diffutils、python3、GNU tar，以及提供 `checkmodule` 和 `semodule_package` 的发行版软件包。

```sh
bash scripts/build-release.sh /tmp/isg-release
bash packaging/rpm/build.sh /tmp/isg-release /tmp/isg-packages
rpm -K /tmp/isg-packages/isg-*.rpm
```

打包脚本可接受第三个参数指定上游版本，默认读取工作区版本。使用同一组发布文件、打包源码、EL8 工具链与 `SOURCE_DATE_EPOCH` 可以复核 RPM 的字节摘要。脚本默认使用 2026-12-07 00:00 UTC 的时间戳。EL9、EL10 的发行验收使用同一份 EL8 RPM。

## 安装与运行

```sh
dnf install /tmp/isg-packages/isg-*.rpm
getent group isg-admin
semodule -s targeted -lfull | awk '$1 == 200 && $2 == "isg"'
matchpathcon /usr/sbin/isgd /usr/bin/isg-sim
systemctl start isgd.service
isgctl status
```

初装后由管理员选择何时启动。发行版应已加载目标驱动，启动时 `/proc/devices` 中的 `nvidia-frontend` 用于建立该服务的设备白名单。先由驱动和 udev 建立正确标记的设备，再启动或重新启动服务。普通登录用户可通过 `/run/isg/isgd.sock` 查询。需要控制权的账号加入 `isg-admin` 后重新登录，使新进程取得补充组。包升级按原有活动状态重新启动服务。卸载保留该组和 `/var/lib/isg`、`/var/lib/isg-sim` 中的状态。

硬件服务仅保留驱动执行管理调用所需的 `CAP_SYS_ADMIN`，限制设备 cgroup、系统调用和可写目录。策略沿用发行版为 NVIDIA 字符设备分配的 `xserver_misc_device_t`，并按 NVIDIA 的 `'F'` ioctl 类型授权。udev 规则只为 NVIDIA PCI 显示控制器增加库存属性 `ISG_GPU_CANDIDATE=1`。不同驱动、GPU 和外部传感器的实机控制与恢复需按硬件验收记录签收。[NVIDIA 内核权限检查](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/kernel-open/common/inc/nv-linux.h) · [NVIDIA ioctl 类型](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/main/kernel-open/common/inc/nv-ioctl-numbers.h) · [EL8 设备访问限制](https://redhat-plumbers.github.io/systemd-rhel8/systemd.resource-control.html) · [硬件验收](../../docs/HARDWARE-ACCEPTANCE.md)

## 用 systemd 运行模拟设备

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
sh packaging/selinux/build.sh /tmp/isg-policy
semodule -s targeted -X 200 -i /tmp/isg-policy/isg.pp
restorecon -v /usr/sbin/isgd /usr/bin/isg-sim
restorecon -Rv /var/lib/isg /var/lib/isg-sim
```

在已安装 `selinux-policy-targeted` 的测试 chroot 中使用 `semodule -n -s targeted -X 200 -i /tmp/isg-policy/isg.pp` 只更新该 chroot 的策略存储。内核 Enforcing 签收还需在目标宿主机实际运行两条 unit，核对进程与套接字标签、普通用户观察、越权请求拒绝、退出恢复和审计日志。包提供的 `isg_connect(domain)` 接口可供独立的受限客户端域接入公共 RPC。

## 可选的受限提供者

管理员为选定的提供者安装独立 uid、gid、root 所有的绑定清单和静态 `isg-plugin-<provider>.service`，在控制服务的受信配置中指定 `--plugin-manifest`。EL 策略为 `/etc/systemd/system` 或 `/usr/lib/systemd/system` 中相应 unit 分配 `isg_plugin_unit_t`。只有这些服务可由控制守护进程启停。安装的可执行文件使用 `/usr/libexec/isg/plugins/<provider>`，经 `restorecon` 后标记为 `isg_plugin_exec_t`。静态 unit 的 `SELinuxContext=system_u:system_r:isg_plugin_t:s0` 选择独立的受限域。使用其他路径时需为该可执行文件设置相同的持久标签。提供者通过 UID 专属 ACL 接入 `/run/isg/plugin-<provider>/provider.sock`。[提供者握手与权限契约](../../docs/discovery/deep/12-plugin-interface-contract.md)
