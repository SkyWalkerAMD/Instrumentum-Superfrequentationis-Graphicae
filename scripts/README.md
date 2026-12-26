# Linux 发布与验收

以下命令从源码根目录运行，输出目录放在源码树外。五个发布程序 `isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker` 在原生 Rocky Linux 8 x86_64 中各构建两次。CI 使用官方 Rust 1.100.1 GNU 工具链，在 Ubuntu runner 上获取工具链和锁定的 crate，再由 Rocky 8 的 glibc 和 GCC 完成编译、链接与装载；并行 `msrv` 作业同时以 Rust `1.89.0` 执行 `cargo +1.89.0 check --locked --offline` 验证最低支持 Rust 版本兼容性。本目录同时提供构建前／打包态静态门禁与实卡回执门禁：`check-systemd-units.py`、`check-udev-rules.py`、`check-shader.py`、`check-package-split.py`、`check-physical-gpu-receipt.py`、`test-rpm-pre-hygiene.sh` 与 `test-deb-postinst-hygiene.sh`（配套离线单元／变异测试见[测试说明](../tests/README.md)）。

```sh
# Rocky 8，配置 GNU Rust 工具链并启用 powertools，以获取桌面开发包。
dnf install gcc gcc-c++ binutils python3 diffutils pkgconf-pkg-config \
    libxkbcommon-devel libxkbcommon-x11-devel wayland-devel libglvnd-devel \
    libX11-devel libXcursor-devel libXi-devel libxcb-devel
cargo fetch --locked --target x86_64-unknown-linux-gnu
bash scripts/verify-reproducible.sh /tmp/isg-release
(cd /tmp/isg-release && sha256sum --check ../isg-release.reproducible.sha256)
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

首次构建使用新目录或空目录。双构建门禁冻结一份源码，在两个独立绝对路径展开，各自使用全新的 Cargo 目标目录和临时目录。脚本对两份发布件分别校验 ABI 和校验和，逐件比较五个 ELF 的 SHA-256 和全部字节。成功后，输出目录中保留一份发布件，旁边的 `.reproducible.sha256` 文件仅记录五个 ELF，可用于比较 main 和 tag。构建固定使用 `SOURCE_DATE_EPOCH=1796601600`，GNU ld 按内容生成 SHA-1 build ID。Rust 编译器包装器会将源码、注册表、每个外部 crate、目标及临时目录映射到固定前缀，包含 GUI 的 EGL 和 GLX 生成绑定。[0.2 差异定位](../docs/V03-SCANNER-PLUGINS-SPEC.md)

单次发布构建可执行 `bash scripts/build-release.sh OUTPUT_DIRECTORY`。`CARGO_TARGET_DIR` 指向源码树外的缓存根目录，实际的目标目录由编译方案和 Rust 输入的两份摘要决定。两种入口均使用 Cargo 的 `--release --locked --offline`，目标为 `x86_64-unknown-linux-gnu`。Rust 使用 `-Ctarget-cpu=x86-64-v2`，EL8 GCC 使用 `-march=x86-64 -mtune=generic`。五个 ELF 均由 `/lib64/ld-linux-x86-64.so.2` 装载。`CARGO_HOME` 可以指向已完成 `cargo fetch` 的缓存或含本地 vendor 配置的目录。

`BUILD-INFO` 格式 2 记录系统、工具链、编译参数、固定的源码时间以及 `cargo_lock_sha256`、`rust_inputs_sha256`、`release_recipe_sha256`。`SHA256SUMS` 覆盖该记录及五个 ELF。运行 `python3 -B scripts/rust_inputs.py --release-recipe .` 可复算 Cargo 配置、构建脚本及编译器包装器的摘要。在源码根目录运行 `python3 -B scripts/rust_inputs.py .` 可独立复算 Rust 输入摘要。输入包括根目录的 Cargo.toml、Cargo.lock 和 crates 下的全部普通文件，遇到符号链接、硬链接或特殊文件则失败。摘要以 ASCII `ISG-RUST-INPUTS-v1` 和一个零字节开头，再按 UTF-8 相对路径的字节排序，逐文件写入四字节大端路径长度、路径字节和文件内容的 32 字节 SHA-256，最后对整体取 SHA-256。

构建在 Cargo 编译前后两次核对输入摘要。`check-elf.sh` 在源码树中会复算摘要，RPM 打包内部只有发布件的暂存目录会校验记录格式和发布件校验和。摘要提供可复核的源码关联，确认发布者身份需独立验证签名。

门禁按数值比较每个 ELF 导入的 GLIBC 符号，上限为 2.28，同时检查加载器、直接依赖、GNU ISA needed/used 位和构建参数。四个无头程序的 DT_NEEDED 限于 glibc、加载器和 libgcc。GUI 另有 X11、Wayland、XKB 和 OpenGL 的 SONAME 清单。缺少 ISA 属性的程序会在日志中标注。`test-elf-rejections.py` 在真实发布件的副本中分别制造工作进程缺失、校验和错误、过高的 GUI GLIBC、无头图形依赖、模拟器 v3 属性、错误编译参数和错误源码摘要，逐项检查门禁能否拒绝。

Nehalem-v1 完整虚拟机先核对每颗在线 CPU 的 v2 指令特性，在云镜像的原有运行库上检查四个无头 ELF 的装载，再运行模拟端到端测试。随后安装签名的桌面运行库，由普通监控账户在 Xvfb 和 Mesa llvmpipe 上渲染 24 帧，核对 GUI 上报的 GL renderer、像素尺寸、权限以及模拟 GPU 的 BDF 与 UUID。[QEMU CPU 与 ABI 对照](https://www.qemu.org/docs/master/system/qemu-cpu-models.html)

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

两个入口均输出 `isg` 与 `isg-gui`，第三个参数可指定上游版本，默认读取 Cargo.toml，且在构包阶段均执行 `check-systemd-units.py`、`check-udev-rules.py` 与 `packaging/desktop/check.py --installed-root` 静态门禁。`isg` 安装 `/usr/sbin/isgd`、`/usr/bin/isgctl`、`/usr/bin/isg-sim` 和 `/usr/libexec/isg/isg-compute-worker`，并提供 systemd 单元、udev 规则、默认不启用的 `/usr/share/isg/compute-video-group.conf`（`0.5.0` 起）与各发行版适用的策略。公共控制套接字是 `/run/isg/isgd.sock`。`isg-compute.socket` 在 `/run/isg-compute/worker.sock` 接受私有连接，每个连接激活一个 `isg-compute@.service`。初装创建 `isg-admin` 系统组和 `isg-compute` 专用系统账户，服务由管理员按需启用。`/usr/share/isg/sim.conf` 可配合 isg-sim.service 启动独立虚拟设备。保留文档的系统还可从 `/usr/share/doc/isg/sim.conf` 读取相同模板。`isg-gui` 精确依赖同版核心，包含普通用户桌面程序 `/usr/bin/isg-gui`、Desktop Entry、SVG 图标及 AppStream 元数据。各包附带对应的第三方授权说明。卸包保留持久状态和授权组。

账户卫生负向变异测试分别由 `scripts/test-rpm-pre-hygiene.sh`（Rocky 8/9/10 RPM `%pre`）与 `scripts/test-deb-postinst-hygiene.sh`（Ubuntu 22/24/26 DEB `DEBIAN/postinst` `configure_identity()`，在 `EXIT` 时恢复 `/etc/{passwd,group,shadow,gshadow}`）执行。实卡硬件验收回执（`physical-gpu-receipt.v1`）在归档前通过 `python3 -B scripts/check-physical-gpu-receipt.py <receipt.json>` 校验模式与隐私门禁。[RPM 卫生测试](test-rpm-pre-hygiene.sh) · [DEB 卫生测试](test-deb-postinst-hygiene.sh) · [实卡回执校验](check-physical-gpu-receipt.py)

`git ls-files -z | python3 scripts/source-archive.py /tmp/isg-src.tar.gz` 按固定顺序、权限和零时间戳生成源码包。所有 `.sh`、DEB 维护脚本及含有效解释器 shebang 的文件使用 0755，其余文件使用 0644。文件清单包含项目缓存、临时测试目录或虚拟机镜像时，脚本会中止。

## v0.4 四目标离线演练

将同一份 v0.4.0 发布目录（五个 ELF、`BUILD-INFO` 与 6 行 `SHA256SUMS`，取自 `d1ff6b9` 的 Actions 产物 `rocky8-release-and-rpm` 或同源 Rocky 8 可复现构建）、正式 v0.4.0 核心包与桌面包、正式 v0.3.0 的 `SHA256SUMS` 与对应旧包放在工程盘。Rocky Linux 8、9、10 共用 EL8 x86_64 RPM 对。Ubuntu 24.04 使用 Noble amd64 DEB 对。v0.4.0 DEB 支持 `packaging/deb/build.sh` 的 `_amd64.deb` 文件名和发行时的 `_ubuntu24.04_amd64.deb` 文件名，每个输入目录只放一种命名的成对文件。

```sh
# 从源码根目录打印四台来宾各自的命令，无需启动来宾或准备文件。
python3 -B scripts/rehearse-v04.py --plan

# 在暂存机只读核对四个目标，可用 --target 只检查一个目标所需的文件。
python3 -B scripts/rehearse-v04.py --preflight \
    --release-dir /staging/v0.4.0/bundle --rpm-dir /staging/v0.4.0/rpm \
    --deb-dir /staging/v0.4.0/deb --baseline-dir /staging/v0.3.0
```

预检先核对正式 v0.3.0 清单自身的 SHA-256 `90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`，再逐个复算所选旧核心包、旧 GUI 包。它验证 `--release-dir` 清单中五个 x86-64 ELF 与 `BUILD-INFO` 的全部字节，并打印暂存 v0.4.0 安装包的文件摘要；脚本不会自动核对 v0.4.0 整包摘要，执行 `--run` 前需对照正式 v0.4.0 `SHA256SUMS` 逐一验证 RPM 和 DEB 整包 SHA-256。[预演脚本](rehearse-v04.py) · [四机最终资产复验手册](../docs/V04-FOUR-MACHINE-REVERIFICATION.md)

原生执行需要已装齐依赖的全新 x86_64 虚拟机，PID 1 为 systemd。Rocky 还需 SELinux Enforcing、正在运行的 auditd、内核审计以及 `rpm2cpio`、`cpio`。Ubuntu 需 `dpkg-deb` 和 GNU tar。将输入及对应源码放入每台虚拟机，在该机运行其发行版对应的一行。示例采用 `--plan` 列出的 `/staging` 布局，`--work-dir` 是存放日志及审计证据的现有目录。

```sh
# 每条命令分别在匹配的可丢弃来宾内执行。
sudo python3 -B scripts/rehearse-v04.py --run --target rocky8 --work-dir /var/tmp
sudo python3 -B scripts/rehearse-v04.py --run --target rocky9 --work-dir /var/tmp
sudo python3 -B scripts/rehearse-v04.py --run --target rocky10 --work-dir /var/tmp
sudo python3 -B scripts/rehearse-v04.py --run --target ubuntu24.04 --work-dir /var/tmp
```

每次执行将发布件复制到 root 创建的独立临时目录，重新校验并运行 `check-elf.sh`。`check-package-split.py` 检查 v0.4.0 安装包的依赖与文件归属，脚本逐个比对包内五个 ELF 与发布清单。从已验证的旧核心包只提取 `usr/bin/isgctl`，核对其摘要，再显式设置 `ISG_BINDIR` 和 `ISG_V03_CTL` 独立运行 `tests/v04_e2e.py`。之后调用 `ISG_PACKAGE_OFFLINE=1` 的 `scripts/test-package.sh`，Rocky 8/9/10 使用 `--enforcing`，Ubuntu 24.04 使用 `--systemd`（不在脚本内运行 `auditd` 门禁），完成 0.3.0 → 0.4.0 → 0.3.0 及服务卸载检查。如传入可选 `--installed-scope-test-bin <PATH>`，脚本会将其校验为 x86-64 ELF 后复制到受信任临时目录，并通过 `ISG_INSTALLED_SCOPE_TEST_BIN` 传递给 `test-package.sh` 执行已安装作用域集成测试。日志分为 `v04-e2e.log` 和 `package-roundtrip.log`，Rocky 另存原始审计记录。[打包和安装态检查](../docs/V04-PACKAGING.md)

### v0.5 参数化四目标离线演练（`rehearse-release.py`）

`scripts/rehearse-v04.py` 保持为固定 `--candidate-version 0.4.0` 与 `--baseline-version 0.3.0` 的向后兼容封装，用于原版 `v0.4.0`（`d1ff6b9`）复验。面向 `v0.5.0` 预发布候选包及后续版本时，使用参数化入口 `scripts/rehearse-release.py`：默认从 `Cargo.toml` 读取 `--candidate-version`（当前 `0.5.0`），默认 `--baseline-version` 为 `0.4.0`（内置 `0.4.0` 清单摘要 `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9` 与 `isgctl` 摘要 `20ed51d5aad7a0800981a6fd75bb86d09ced5d90e8bd8192015cc9fd457a1742`，运行 `tests/v04_e2e.py` 时传入 `ISG_V04_CTL`），同时支持 `--baseline-version 0.3.0`（注入 `ISG_V03_CTL`）、自定义 `--baseline-sha256`／`--old-ctl-sha256`、`--installed-scope-test-bin` 以及可选 `--candidate-sha256 <PATH>`（在 `--plan`、`--preflight` 与 `--run` 中校验暂存候选 RPM/DEB 清单摘要；`--run` 同时在安装前校验 DEB 载荷中的 `isg-compute@.service` 与 `>= 0.5.0` 时的 `usr/share/isg/compute-video-group.conf`）。主目录参数为 `--release-dir` 与 `--work-dir`（兼容 `--bundle-dir`／`--out-dir` 别名），默认暂存路径为 `/staging/v<candidate>/{bundle,rpm,deb}` 与 `/staging/v<baseline>`。CI 的 `assets` 作业会在最终构建产物上对 `0.4.0` 与 `0.3.0` 两个基线实际运行 `--preflight --candidate-sha256`。[参数化预演脚本](rehearse-release.py) · [0.5 预发布说明](../docs/V05-PRERELEASE-NOTES.md)

```sh
# 查看默认 v0.4.0 -> 0.5.0 -> v0.4.0 或 v0.3.0 -> 0.5.0 -> v0.3.0 计划
python3 -B scripts/rehearse-release.py --plan
python3 -B scripts/rehearse-release.py --plan --candidate-version 0.5.0 --baseline-version 0.3.0

# 暂存机只读预检（可加 --target <目标>、--candidate-sha256 <SHA256SUMS> 与 --installed-scope-test-bin <ELF>）
python3 -B scripts/rehearse-release.py --preflight \
    --candidate-version 0.5.0 --baseline-version 0.4.0 \
    --release-dir /staging/v0.5.0/bundle --rpm-dir /staging/v0.5.0/rpm \
    --deb-dir /staging/v0.5.0/deb --baseline-dir /staging/v0.4.0 \
    --candidate-sha256 /staging/v0.5.0/SHA256SUMS
```

可另外以普通账户在装有 CPU Vulkan ICD 的原生 Linux 上验证实际提交和读回。设 `ISG_BINDIR` 为已校验的五个发布程序所在目录，按平台选择以下一条命令。Rocky 8.10 的两个 Mesa 变量只传给本次软件验证进程。结果记录为软件 Vulkan 验证。[计算工作进程](../docs/V04-COMPUTE-WORKER.md)

```sh
# 常规 CPU Vulkan ICD
"$ISG_BINDIR/isg-compute-worker" --self-check-vulkan-software

# Rocky Linux 8.10 的发行版 Mesa lavapipe
RH_SW_VULKAN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json \
    "$ISG_BINDIR/isg-compute-worker" --self-check-vulkan-software
```

## 验证已安装的包

下列脚本在全新、可丢弃的测试系统安装并移除 ISG。它核对已安装程序与原发布件逐字节一致，运行动态加载器、独立进程端到端测试，并验证卸载后包内容与持久状态。RPM 还验证 targeted 策略存储中的模块注册与移除。已装齐依赖的离线镜像可用 `sudo env ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh ...`。DEB 使用 `dpkg -i` 安装指定的本地文件，再用 `apt-get check` 验证依赖，卸载时禁止下载。DNF 只使用本地 RPM 和已安装的软件包。

```sh
# 完整 Ubuntu VM，PID 1 为 systemd，安装 dbus-daemon、python3-dbus、python3-gi、util-linux。
sudo env ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh deb /tmp/isg-release /tmp/isg-deb/isg_0.5.0-1_amd64.deb /tmp/isg-deb/isg-gui_0.5.0-1_amd64.deb \
    --upgrade-from /tmp/previous/isg_0.4.0-1_ubuntu24.04_amd64.deb \
    --upgrade-from-gui /tmp/previous/isg-gui_0.4.0-1_ubuntu24.04_amd64.deb --systemd

# 已装齐依赖的 Rocky 容器用户态。
ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/isg-0.5.0-1.el8.x86_64.rpm /tmp/isg-rpm/isg-gui-0.5.0-1.el8.x86_64.rpm \
    --upgrade-from /tmp/previous/isg-0.4.0-1.el8.x86_64.rpm \
    --upgrade-from-gui /tmp/previous/isg-gui-0.4.0-1.el8.x86_64.rpm

# UBI 8 / 9 / 10，从本版的公开仓获取依赖，再离线安装并验收 RPM。
bash scripts/test-ubi.sh /tmp/isg-release /tmp/isg-rpm/isg-0.5.0-1.el8.x86_64.rpm /tmp/isg-rpm/isg-gui-0.5.0-1.el8.x86_64.rpm \
    --upgrade-from /tmp/previous/isg-0.4.0-1.el8.x86_64.rpm \
    --upgrade-from-gui /tmp/previous/isg-gui-0.4.0-1.el8.x86_64.rpm

# 已注册、SELinux Enforcing 的完整 RHEL VM，PID 1 为 systemd。
sudo env ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh rpm /tmp/isg-release /tmp/isg-rpm/isg-0.5.0-1.el8.x86_64.rpm /tmp/isg-rpm/isg-gui-0.5.0-1.el8.x86_64.rpm \
    --upgrade-from /tmp/previous/isg-0.4.0-1.el8.x86_64.rpm \
    --upgrade-from-gui /tmp/previous/isg-gui-0.4.0-1.el8.x86_64.rpm --enforcing
```

升级输入取自已核验 `SHA256SUMS` 的 0.4.0 或 0.3.0（亦兼容历史 0.2.0）正式核心包与桌面包（将上例 `--upgrade-from`／`--upgrade-from-gui` 替换为对应 `0.3.0` 包即可验证 `v0.3.0 -> 0.5.0 -> v0.3.0` 的 `< 0.4.0` 降级触发回归）。测试用旧程序在模拟设备上保存配置并选择启动槽位，以原生包管理器同时升级已装的核心和 GUI，再核对持久状态、管理员配置的内容和权限、授权组 GID 以及新程序的读回结果。启用 systemd 验收时，升级期间保持模拟后端的 drop-in 和两个活动服务，核验新进程正在运行已安装的 ELF。脚本随后独立安装和移除 GUI，降级到原来的正式包对并重开配置：降级回 0.3.0 时核对旧提供者入口字节以及工作进程、计算单元、`compute-video-group.conf` 与私有套接字的清理；降级回 0.4.0 时则核对原 0.4.0 提供者入口与计算工作进程恢复、`compute-video-group.conf` 已被移除且 `isg-compute.socket` 保持活动，最后验证卸载、核心重新安装和再次卸载。EL Enforcing 还核对已加载策略对被动 HID、提供者套接字和输入文件的访问决定。

完整 systemd 主机通过私有套接字实际激活计算工作进程，核对内核对端凭据、沙箱属性和断开连接后的进程退出；在 Ubuntu 24.04 `--systemd` CI 作业中，还会实测将 `/usr/share/isg/compute-video-group.conf` 临时安装至 `/run/systemd/system/isg-compute@.service.d/video-group.conf` 后默认 `test-installed-compute.py` 闭环失败、`--allow-video-group` 通过，以及移除后恢复默认通过。随后启动手册中的回放提供者，检查包内受限入口的进程身份、握手、16 项已轮询的遥测源，以及合成数据的 `stale` 标记。每个整机测试独占本机的软件包数据库、测试账户和服务配置。[安装态计算检查](test-installed-compute.py) · [安装态提供者检查](test-installed-provider.sh)

Enforcing 验收覆盖基线安装至最终卸载，要求内核审计启用、起止丢失计数均为零。默认要求原始 AVC 与 USER_AVC 均为零。Rocky 8 事务窗口仅接受发行版系统 D-Bus 进程发出的精确 policyload 通知。逐条记录将原文、UTC、序号与已成功的具名事务、内核策略加载和实际加载进程关联。另行记录当前候选版（如 0.5.0；兼容 0.4.0）控制器重启，再从已在线的模拟设备和插件读取至少 15 秒。历史 0.2.0 基线在此步骤前还会撤销临时 NSS 兼容模块。独立稳态窗口要求原始 AVC、USER_AVC、策略重载和丢失计数均为零。`test-package-audit.py` 支持 `--candidate-version`（默认读取 `Cargo.toml`）与 `--baseline-version`（支持 `0.2.0`、`0.3.0`、`0.4.0` 等），由 `test-package.sh` 按待测包版本自动传入。脚本打印证据目录，可用 `ISG_PACKAGE_AUDIT_DIR` 指定其上级目录。目录包含按时间抓取的完整原始事件、边界标记和实时策略状态。[生命周期审计](test-package-audit.py)

Rocky 8 每次装卸还记录 SELinux 状态页和内核访问判定中的策略代次。冷启动状态页可以显示 0，此时第一次事务要求实测代次从 1 增至 2。完整原始区间内，每笔事务必须各有一条成功的内核加载、同一序号的成功写入系统调用，以及一条可归属的 D-Bus 通知。`lifecycle.json` 的 `missing_notice_seqnos` 列出缺少的通知，任何缺失都会使验收失败。[Linux 4.18 SELinux 状态页实现](https://github.com/torvalds/linux/blob/v4.18/security/selinux/ss/status.c#L47-L62)

Rocky 8 还会在同一次事务中验证显式停止。测试暂停已验明身份的合成提供者，正常停止控制器，直接从系统总线核对控制器发出的 `StopUnit`、PID 1 的作业答复和 `JobRemoved` 的 `done` 结果。`managed.json`、`restart.json`、`steady.json` 和 `held.json` 各记录本窗口的审计序号、原始 AVC/USER_AVC 数量、前后内核策略序号与丢失计数。`runtime-inputs.json` 将核心 RPM 与已安装程序的 SHA-256 绑定，`stop-job.json` 和两份 D-Bus 原文保留实际进程、调用与作业证据。该测试需要发行版提供的 `python3-dbus`、`dbus-monitor` 和 `stdbuf`。[显式停止检查](../tests/installed_provider_stop.py)

Ubuntu 24.04 安装 `xvfb xauth dbus-daemon mutter libgl1-mesa-dri libegl-mesa0 libglx-mesa0` 以及两份 ISG 包的依赖。给上面的 `--systemd` 命令设置 `ISG_PACKAGE_GUI_DISPLAY=both`，即可在同一次安装中依次以普通监控和管理账户运行 Xvfb/X11 与 Mutter 原生 Wayland。每次窗口须报告已认证的设备、正确权限、48 个实际显示帧和 Glow/llvmpipe 渲染。只检测某个后端时取 `x11` 或 `wayland`。Enforcing 主机原有的 `ISG_SELINUX_GUI_DISPLAY` 单值同样可用。未指定后端时按常规包流程运行。[安装态桌面检查](test-installed-gui.sh)

GitHub Actions 默认使用三台 Ubuntu VM、三个 Rocky 镜像和三个公开 UBI 镜像。UBI 从公开 BaseOS 和 AppStream 安装核心运行库，并查询可用的公开 CodeReady Builder。若仓库缺少桌面依赖 `libxkbcommon-x11.so.0()(64bit)`，日志会标明缺少的 SONAME。该行仍实际升级并运行核心、核对 SELinux 策略、检查 GUI RPM 关系和四项桌面文件内容。具备桌面依赖的系统还执行两个包的完整安装与卸载。[Red Hat UBI 仓库 ID](https://access.redhat.com/kb/4238681) · [GitHub 托管 runner](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)

Rocky 和 UBI 的容器运行参数包含 `--rm --volume /var/lib/selinux`。libsemanage 在匿名卷中提交策略目录的重命名操作，容器退出时 Docker 同时删除这个卷。

完整 Ubuntu 和 RHEL 主机在启用 sim.conf 后检查两个活动服务的 `/proc/<pid>/status`，要求 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd` 全零。测试向已安装服务发送 SIGKILL，验证 ExecStopPost 恢复和自动重启，再执行单独的 systemd 与私有 D-Bus 端到端测试。`.github/workflows/linux.yml` 默认全发行版主矩阵测试 `v0.4.0 -> 0.5.0 -> v0.4.0`，并在 Rocky 8 与 Ubuntu 24.04 保留 `v0.3.0 -> 0.5.0 -> v0.3.0` 的 `< 0.4.0` 降级触发回归。完整 RHEL 验收使用手动工作流输入 `full_rhel` 和带 `rhel-8`、`rhel-9`、`rhel-10` 标签的可丢弃注册 runner，额外检查 Enforcing 状态与两个进程的 SELinux 域（`v0.4.0` 与 `v0.5.0` 预发布筹备均保持自托管 `full_rhel` 默认关闭，改用离线四机矩阵复验 Rocky 8／9／10 Enforcing 与 Ubuntu 24.04，见[四机终稿复验手册](../docs/V04-FOUR-MACHINE-REVERIFICATION.md)与[0.5 预发布说明](../docs/V05-PRERELEASE-NOTES.md)）。GPU、驱动和电源硬件依照独立验收表记录。[硬件验收](../docs/HARDWARE-ACCEPTANCE.md)
