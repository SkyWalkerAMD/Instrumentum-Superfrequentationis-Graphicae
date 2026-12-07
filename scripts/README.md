# Linux 发布与验收

以下命令从源码根目录运行，输出目录放在源码树外。四个发布程序 `isgd`、`isgctl`、`isg-sim`、`isg-gui` 由同一次原生 Rocky Linux 8 x86_64 构建产生。CI 使用官方 Rust 1.100.1 GNU 工具链，在 Ubuntu runner 上获取工具链和锁定的 crate，再由 Rocky 8 的 glibc 和 GCC 完成编译、链接与装载。

```sh
# Rocky 8，配置 GNU Rust 工具链并启用 powertools，以获取桌面开发包。
dnf install gcc gcc-c++ binutils python3 diffutils pkgconf-pkg-config \
    libxkbcommon-devel libxkbcommon-x11-devel wayland-devel libglvnd-devel \
    libX11-devel libXcursor-devel libXi-devel libxcb-devel
cargo fetch --locked --target x86_64-unknown-linux-gnu
export CARGO_TARGET_DIR=/tmp/isg-cargo-target
bash scripts/build-release.sh /tmp/isg-release
bash scripts/check-elf.sh /tmp/isg-release
```

桌面构建通过 `winit` 使用 KDE 的 Wayland blur 接口。`wayland-protocols-plasma` 0.3.12 按其 XML 生成 Rust 客户端绑定。桌面包附带该接口未经修改的源码、作者声明和 LGPL-2.1-or-later 正文。所有 ISG 源码和依赖版本见同一版本的源码包与 `Cargo.lock`。[接口源码](../licenses/wayland-blur.xml) · [上游 crate](https://crates.io/crates/wayland-protocols-plasma/0.3.12) · [桌面第三方声明](../licenses/GUI-NOTICES.txt)

要修改该接口并重新链接桌面程序，在源码包的独立副本中，从下列命令开始。`cargo vendor` 获取锁定的依赖。随后可编辑 `$work/plasma/plasma-wayland-protocols/src/protocols/blur.xml`，重复最后的构建命令。生成的程序位于 `$work/target/release/isg-gui`，使用普通账户启动。

```sh
work=$(mktemp -d)
cargo vendor --locked --versioned-dirs "$work/vendor" > "$work/vendor.toml"
cp -R "$work/vendor/wayland-protocols-plasma-0.3.12" "$work/plasma"
chmod -R u+w "$work/plasma"
cp licenses/wayland-blur.xml "$work/plasma/plasma-wayland-protocols/src/protocols/blur.xml"
printf '\n[patch.crates-io]\nwayland-protocols-plasma = { path = "%s/plasma" }\n' "$work" >> Cargo.toml
CARGO_TARGET_DIR="$work/target" cargo --config "$work/vendor.toml" build --offline --release -p isg-gui
```

首次构建使用新目录或空目录。相同产物可重复校验后复用，另一批产物使用独立目录。`CARGO_TARGET_DIR` 指定源码树外的缓存根目录，Cargo 的实际目标目录为 `$CARGO_TARGET_DIR/<rust_inputs_sha256>`。发布构建使用 `--locked --offline`。`CARGO_HOME` 可以指向已完成 `cargo fetch` 的缓存或含本地 vendor 配置的目录。

`BUILD-INFO` 格式 2 记录系统、工具链、编译参数、`cargo_lock_sha256` 和 `rust_inputs_sha256`。`SHA256SUMS` 覆盖该记录及四个 ELF。在源码根目录运行 `python3 -B scripts/rust_inputs.py .` 可独立复算 Rust 输入摘要。输入包括根目录的 Cargo.toml、Cargo.lock 和 crates 下的全部普通文件，遇到符号链接、硬链接或特殊文件则失败。摘要以 ASCII `ISG-RUST-INPUTS-v1` 和一个零字节开头，再按 UTF-8 相对路径的字节排序，逐文件写入四字节大端路径长度、路径字节和文件内容的 32 字节 SHA-256，最后对整体取 SHA-256。

构建在 Cargo 编译前后两次核对输入摘要。`check-elf.sh` 在源码树中会复算摘要，RPM 打包内部只有发布件的暂存目录会校验记录格式和发布件校验和。摘要提供可复核的源码关联，确认发布者身份需独立验证签名。

门禁按数值比较每个 ELF 导入的 GLIBC 符号，上限为 2.28，同时检查加载器、直接依赖、GNU ISA needed/used 位和构建参数。无头程序的 DT_NEEDED 仅允许 glibc、加载器和 libgcc；GUI 另有 X11、Wayland、XKB 和 OpenGL 的 SONAME 清单。缺少 ISA 属性的程序会在日志中标注。`test-elf-rejections.py` 在真实发布件的副本中分别注入校验和错误、过高的 GUI GLIBC、无头图形依赖、模拟器 v3 属性、错误编译参数和错误源码摘要，逐项检查门禁能否拒绝。

Nehalem-v1 完整虚拟机先核对每颗在线 CPU 的 v2 指令特性，再在原有云镜像的运行库上执行三个无头程序的完整模拟端到端测试。随后安装签名的桌面运行库，由普通监控账户在 Xvfb 和 Mesa llvmpipe 上渲染 24 帧，核对 GUI 上报的 GL renderer、像素尺寸、权限以及模拟 GPU 的 BDF 与 UUID。[QEMU CPU 与 ABI 对照](https://www.qemu.org/docs/master/system/qemu-cpu-models.html)

```sh
# 已启动的 Rocky 8 v2 虚拟机。
sudo bash scripts/check-v2.sh /tmp/isg-release --headless
xargs sudo dnf -y install < scripts/v2-desktop-rpms.txt
sudo bash scripts/check-v2.sh /tmp/isg-release --desktop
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

两个入口均输出 `isg` 与 `isg-gui`，第三个参数可指定上游版本，默认读取 Cargo.toml。`isg` 包含原有三个无头程序、服务、udev 规则与各发行版适用的策略。初装创建 isg-admin 系统组，服务由管理员按需启用。`/usr/share/isg/sim.conf` 可配合 isg-sim.service 启动独立虚拟设备。保留文档的系统还可从 `/usr/share/doc/isg/sim.conf` 读取相同模板。`isg-gui` 精确依赖同版核心，包含普通用户桌面程序、Desktop Entry、SVG 图标及 AppStream 元数据。各包附带对应的第三方授权说明。卸包保留持久状态和授权组。

`git ls-files -z | python3 scripts/source-archive.py /tmp/isg-src.tar.gz` 按固定顺序、权限和零时间戳生成源码包；文件清单包含项目缓存、临时测试目录或虚拟机镜像时，脚本会中止。

## 验证已安装的包

下列脚本在全新、可丢弃的测试系统安装并移除 ISG。它核对已安装程序与原发布件逐字节一致，运行动态加载器、独立进程端到端测试，并验证卸载后包内容与持久状态。RPM 还验证 targeted 策略存储中的模块注册与移除。已装齐依赖的离线镜像可用 `sudo env ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh ...`。DEB 使用 `dpkg -i` 安装指定的本地文件，再用 `apt-get check` 验证依赖，卸载时禁止下载。DNF 只使用本地 RPM 和已安装的软件包。

```sh
# 完整 Ubuntu VM，PID 1 为 systemd，安装 dbus-daemon、python3-dbus、python3-gi、util-linux。
sudo bash scripts/test-package.sh deb /tmp/isg-release /tmp/isg-deb/isg_*.deb /tmp/isg-deb/isg-gui_*.deb \
    --upgrade-from /tmp/previous/isg_0.1.0-1_ubuntu24.04_amd64.deb --systemd

# Rocky 容器用户态
bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/isg-0.*.rpm /tmp/isg-rpm/isg-gui-*.rpm \
    --upgrade-from /tmp/previous/isg-0.1.0-1.el8.x86_64.rpm

# UBI 8 / 9 / 10，从本版的公开仓获取依赖，再离线安装并验收 RPM。
bash scripts/test-ubi.sh /tmp/isg-release /tmp/isg-rpm/isg-0.*.rpm /tmp/isg-rpm/isg-gui-*.rpm \
    --upgrade-from /tmp/previous/isg-0.1.0-1.el8.x86_64.rpm

# 已注册、SELinux Enforcing 的完整 RHEL VM，PID 1 为 systemd。
sudo bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/isg-0.*.rpm /tmp/isg-rpm/isg-gui-*.rpm \
    --upgrade-from /tmp/previous/isg-0.1.0-1.el8.x86_64.rpm --enforcing
```

升级输入取自已核验 SHA256SUMS 的 0.1.0 正式发行件。测试先用旧程序保存实际 GPU 绑定配置并选择启动槽位，升级后检查状态文件摘要，用新接口读回配置；随后验证独立安装核心、按需增加及移除 GUI、卸载或清除核心后的状态与系统组。PID 1 为 systemd 时，普通监控用户和管理组成员分别查询各自的身份，图形包安装与移除期间还会核对服务 PID。

GitHub Actions 默认使用三台 Ubuntu VM、三个 Rocky 镜像和三个公开 UBI 镜像。UBI 从公开 BaseOS 和 AppStream 安装核心运行库，并查询可用的公开 CodeReady Builder。若仓库缺少桌面依赖 `libxkbcommon-x11.so.0()(64bit)`，日志会标明缺少的 SONAME。该行仍实际升级并运行核心、核对 SELinux 策略、检查 GUI RPM 关系和四项桌面文件内容。具备桌面依赖的系统还执行两个包的完整安装与卸载。[Red Hat UBI 仓库 ID](https://access.redhat.com/kb/4238681) · [GitHub 托管 runner](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

Rocky 和 UBI 的容器运行参数包含 `--rm --volume /var/lib/selinux`。libsemanage 在匿名卷中提交策略目录的重命名操作，容器退出时 Docker 同时删除这个卷。

完整 Ubuntu 和 RHEL 主机在启用 sim.conf 后检查两个活动服务的 `/proc/<pid>/status`，要求 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd` 全零。测试向已安装服务发送 SIGKILL，验证 ExecStopPost 恢复和自动重启，再执行单独的 systemd 与私有 D-Bus 端到端测试。完整 RHEL 验收使用手动工作流输入 `full_rhel` 和带 `rhel-8`、`rhel-9`、`rhel-10` 标签的可丢弃注册 runner，额外检查 Enforcing 状态与两个进程的 SELinux 域。GPU、驱动和电源硬件依照独立验收表记录。[硬件验收](../docs/HARDWARE-ACCEPTANCE.md)
