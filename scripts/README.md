# Linux 发布与验收

以下命令从源码根目录运行，输出目录放在源码树外。三件发布程序由同一次原生 Rocky Linux 8 x86_64 构建产生。CI 使用官方 Rust 1.100.1 GNU 工具链，在 Ubuntu runner 上获取工具链和锁定的 crate，再由 Rocky 8 的 glibc 和 GCC 完成编译、链接与装载。

```sh
# Rocky 8，安装 gcc、gcc-c++、binutils、python3、diffutils，配置 Rust 的 PATH。
export CARGO_TARGET_DIR=/tmp/isg-cargo-target
bash scripts/build-release.sh /tmp/isg-release
bash scripts/check-elf.sh /tmp/isg-release
```

首次构建使用新目录或空目录。相同产物可重复校验后复用，另一批产物使用独立目录。`CARGO_TARGET_DIR` 指定源码树外的缓存根目录，Cargo 的实际目标目录为 `$CARGO_TARGET_DIR/<rust_inputs_sha256>`，同一组源码内容可以复用编译结果。离线构建可将 `CARGO_HOME` 指向已运行 `cargo fetch --locked --target x86_64-unknown-linux-gnu` 的缓存，并设置 `CARGO_NET_OFFLINE=true`。

`BUILD-INFO` 格式 2 记录系统、工具链、编译参数、`cargo_lock_sha256` 和 `rust_inputs_sha256`。`SHA256SUMS` 覆盖该记录及三个程序。在源码根目录运行 `python3 -B scripts/rust_inputs.py .` 可独立复算 Rust 输入摘要。输入包括根目录的 Cargo.toml、Cargo.lock 和 crates 下的全部普通文件，遇到符号链接、硬链接或特殊文件则失败。摘要以 ASCII `ISG-RUST-INPUTS-v1` 和一个零字节开头，再按 UTF-8 相对路径的字节排序，逐文件写入四字节大端路径长度、路径字节和文件内容的 32 字节 SHA-256，最后对整体取 SHA-256。

构建在 Cargo 编译前后两次核对输入摘要。`check-elf.sh` 在源码树中会复算摘要，RPM 打包内部只有发布件的暂存目录会校验记录格式和发布件校验和。摘要提供可复核的源码关联，确认发布者身份需独立验证签名。

门禁按数值比较每个 ELF 所需的 GLIBC 版本，上限为 2.28，并核对加载器、直接依赖、GNU ISA needed/used 位和构建参数。缺少 ISA 属性的程序会在日志中标注。`python3 -B scripts/test-elf-rejections.py /tmp/isg-release` 对真实发布件的副本逐项验证校验和、GLIBC 版本、v3 属性、构建参数和 Rust 源码摘要检查均能拒绝相应错误。完整 Rocky 8 虚拟机以 Nehalem-v1 CPU 启动，由 guest 内核直接执行三份 ELF，使 `/proc/<pid>/exe`、对端凭据、pidfd 和进程信号反映实际的控制进程。门禁检查每颗在线 CPU 的 v2 特性和 AVX 等扩展，再执行完整模拟端到端测试。[QEMU CPU 与 ABI 对照](https://www.qemu.org/docs/master/system/qemu-cpu-models.html)

```sh
# 已启动的 Rocky 8 v2 虚拟机，需 binutils、diffutils、python36、shadow-utils、util-linux。
sudo bash scripts/check-v2.sh /tmp/isg-release
```

从 Ubuntu 宿主启动同一验收时，先在有网络的 Rocky 8 中安装 `dnf-plugins-core createrepo_c`，再运行 `bash scripts/prepare-v2-rpms.sh /tmp/isg-v2-rpms`，将整个 RPM 仓库复制到宿主。Ubuntu 需要 qemu-system-x86、qemu-utils、cloud-image-utils、openssh-client、curl、binutils、diffutils 和 Python 3。以下命令校验 Rocky 发布的固定 SHA-256，在临时写层中启动完整系统。原始镜像缺少 python3 命令和 readelf，虚拟机从本地仓安装签名 RPM。测试期间仅开放绑定到宿主回环地址的临时 SSH 转发。[Rocky 镜像校验清单](https://download.rockylinux.org/pub/rocky/8.10/images/x86_64/Rocky-8-GenericCloud-Base-8.10-20240528.0.x86_64.qcow2.CHECKSUM)

```sh
# 在线获取官方镜像，或在第三个参数提供已缓存的同一镜像以完全离线重放。
bash scripts/run-v2-vm.sh /tmp/isg-release /tmp/isg-v2-rpms
bash scripts/run-v2-vm.sh /tmp/isg-release /tmp/isg-v2-rpms /cache/Rocky-8-GenericCloud-Base-8.10-20240528.0.x86_64.qcow2
```

## 构包

在每个目标 Ubuntu 上安装 systemd、udev、dpkg、binutils、python3 和 diffutils 后构包。脚本从这台机器的 systemd 和 udev 软件包中查询发行版使用的 vendor 目录。Jammy 使用 /lib，当前 Noble 和 Resolute 使用 /usr/lib。包维护者可通过 DEBFULLNAME 和 DEBEMAIL 设置控制字段，本地构建默认使用 root@localhost。

```sh
# Ubuntu 22.04 / 24.04 / 26.04 amd64
bash packaging/deb/build.sh /tmp/isg-release /tmp/isg-deb

# Rocky 8 x86_64，需 rpmbuild、checkmodule 和 semodule_package。
bash packaging/rpm/build.sh /tmp/isg-release /tmp/isg-rpm
```

两个入口均接受第三个参数以指定上游版本，默认读取 Cargo.toml。初装创建 isg-admin 系统组，服务由管理员按需启用。包内的 `/usr/share/isg/sim.conf` 可配合 isg-sim.service 启动独立虚拟设备。保留文档的系统还可从 `/usr/share/doc/isg/sim.conf` 读取相同模板。卸包会保留持久状态和授权组。

## 验证已安装的包

下列脚本在全新、可丢弃的测试系统安装并移除 ISG。它核对已安装程序与原发布件逐字节一致，运行动态加载器、独立进程端到端测试，并验证卸载后包内容与持久状态。RPM 还验证 targeted 策略存储中的模块注册与移除。已装齐依赖的离线镜像可用 `sudo env ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh ...`。DEB 使用 `dpkg -i` 安装指定的本地文件，再用 `apt-get check` 验证依赖，卸载时禁止下载。DNF 只使用本地 RPM 和已安装的软件包。

```sh
# 完整 Ubuntu VM，PID 1 为 systemd，安装 dbus-daemon、python3-dbus、python3-gi、util-linux。
sudo bash scripts/test-package.sh deb /tmp/isg-release /tmp/isg-deb/*.deb --systemd

# Rocky 容器用户态
bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/*.rpm

# UBI 8 / 9 / 10，从本版的公开仓获取依赖，再离线安装并验收 RPM。
bash scripts/test-ubi.sh /tmp/isg-release /tmp/isg-rpm/*.rpm

# 已注册、SELinux Enforcing 的完整 RHEL VM，PID 1 为 systemd。
sudo bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/*.rpm --enforcing
```

GitHub Actions 默认运行三台 Ubuntu VM、三个官方 Rocky 镜像和三个公开 UBI 镜像。UBI 8/9 使用 `ubi-8`、`ubi-9` 前缀，UBI 10 使用 `ubi-10-for-x86_64`。每行只启用后缀为 `-baseos-rpms` 和 `-appstream-rpms` 的两个公开仓获取依赖，随后离线安装同一套 RPM，运行已安装程序的端到端测试，核对 targeted 策略模块的注册、卸载和持久状态。[Red Hat UBI 仓库 ID](https://access.redhat.com/kb/4238681) · [GitHub 托管 runner](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

Rocky 和 UBI 的容器运行参数包含 `--rm --volume /var/lib/selinux`。libsemanage 在匿名卷中提交策略目录的重命名操作，容器退出时 Docker 同时删除这个卷。

完整 Ubuntu 和 RHEL 主机在启用 sim.conf 后检查两个活动服务的 `/proc/<pid>/status`，要求 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd` 全零。测试向已安装服务发送 SIGKILL，验证 ExecStopPost 恢复和自动重启，再执行单独的 systemd 与私有 D-Bus 端到端测试。完整 RHEL 验收使用手动工作流输入 `full_rhel` 和带 `rhel-8`、`rhel-9`、`rhel-10` 标签的可丢弃注册 runner，额外检查 Enforcing 状态与两个进程的 SELinux 域。GPU、驱动和电源硬件依照独立验收表记录。[硬件验收](../docs/HARDWARE-ACCEPTANCE.md)
