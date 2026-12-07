# Linux 发行与 ABI 审计

**2026-12-07 签收。** ISG 0.1.0 的同一组三件 EL8 ELF 在九个发行版用户态完成安装、18 项独立进程测试和卸载。完整 Ubuntu 24.04 与 Rocky 8 Enforcing 通过已安装服务的强杀恢复。完整 Rocky 8 的 8 核 Nehalem 虚拟机通过 v2 运行验收。**完整 RHEL 8、9、10 尚无 Enforcing 整机签收。**

## 九个发行版用户态

九行均在禁网容器中执行。Ubuntu 按目标版本构建 DEB，Rocky 和 UBI 使用同一个 EL8 RPM。每行均将安装后的三个程序与发行件逐字节比较，用目标系统加载器解析依赖，运行 18 项进程用例，再验证程序、unit、udev 规则及模拟示例随包移除，持久状态标记和授权组保留。六个 RPM 环境还验证了 targeted 存储中策略模块的注册和移除。[包测试入口](../../scripts/test-package.sh)

| 实测用户态 | glibc | 包事务及进程用例 | 18 项进程用时（秒） | 整行用时（秒） |
| --- | --- | --- | ---: | ---: |
| Ubuntu 22.04 | 2.35 | DEB 通过，18/18 | 28.072 | 157 |
| Ubuntu 24.04 | 2.39 | DEB 通过，18/18 | 13.633 | 65 |
| Ubuntu 26.04 | 2.43 | DEB 通过，18/18 | 11.744 | 53 |
| Rocky Linux 8.10 | 2.28 | RPM 通过，18/18 | 14.355 | 283 |
| Rocky Linux 9.9 | 2.34 | RPM 通过，18/18 | 15.369 | 107 |
| Rocky Linux 10.3 | 2.39 | RPM 通过，18/18 | 20.955 | 110 |
| RHEL 用户态，UBI 8.10 | 2.28 | RPM 通过，18/18 | 15.561 | 220 |
| RHEL 用户态，UBI 9.9 | 2.34 | RPM 通过，18/18 | 17.700 | 132 |
| RHEL 用户态，UBI 10.3 | 2.39 | RPM 通过，18/18 | 19.479 | 101 |

基础镜像也逐个禁网启动，核实系统版本、工具、安装依赖及三个待安装路径。三个 Ubuntu 的 `dpkg --audit` 均为空。26.04 使用缓存的官方 DEB 完成配置，`apt-get --no-download check` 通过，重新启动保存的镜像后读得 libc6 2.43-2ubuntu2.7、systemd/udev 259.9-0ubuntu0.1。UBI 是 Red Hat 发布的软件子集，以上容器共享 Linux 6.8 宿主内核。[Red Hat UBI 仓库和软件范围](https://access.redhat.com/kb/4238681)

## 整机与权限

| 完整系统 | 实测结果 |
| --- | --- |
| Ubuntu 24.04.5，内核 6.8.0-151-generic | 正式 DEB 安装与 purge 通过。进程 18/18（31.747 秒）、已装服务强杀恢复 1/1、独立 systemd 用例 2/2（22.646 秒）。 |
| Rocky 8.10 Enforcing，内核 4.18.0-553.el8_10.x86_64 | 正式 RPM 安装及移除通过。进程 18/18（15.412 秒）、已装服务强杀恢复 1/1、独立 systemd 用例 2/2（17.631 秒）。活动服务域分别通过 `isgd_t`、`isg_sim_t` 断言。 |
| Rocky 8.10，8 核 Nehalem，glibc 2.28 | 完整 QEMU guest 逐核核对 v2 能力及 AVX 等扩展，原始三件 ELF 由 guest 内核执行。进程 18/18，16.394 秒。 |
| 完整 RHEL 8 | 未实测。UBI 8.10 已通过上表用户态验收。 |
| 完整 RHEL 9 | 未实测。UBI 9.9 已通过上表用户态验收。 |
| 完整 RHEL 10 | 未实测。UBI 10.3 已通过上表用户态验收。 |

Ubuntu 与 Rocky 两个已安装服务的整机用例都比对了守护进程和模拟器看到的两张卡的 BDF、UUID。模拟配置下，两条 unit 的活动进程均实读 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd=0`。对控制服务发送 SIGKILL 后，包内原 unit 的 `ExecStopPost` 和重启链通过验证。两项额外的 systemd 用例另用隔离的服务与 D-Bus 夹具。[已装 unit 验收](../../tests/run-installed-unit-e2e.sh) · [systemd 夹具](../../tests/run-systemd-e2e.sh)

硬件 unit 的能力边界只保留 `CAP_SYS_ADMIN`，设备 cgroup 允许 NVIDIA 前端字符设备读写。两个 unit 均启用 `NoNewPrivileges`，套接字限于 `AF_UNIX`，系统调用限于原生架构的 `@system-service`。硬件 unit 另排除 mount、module、raw-io 等组。模拟 drop-in 清空能力与设备授权。`Seccomp=2` 证实已装进程处于过滤模式。SELinux 策略对 NVIDIA 设备类型声明 `0x4600–0x46ff` 的 ioctl 扩展权限，EL8 的 READY 通知补充规则仅授予模拟器对 `kernel_t` 数据报套接字的 `sendto`。udev 规则只在 NVIDIA PCI 显示控制器上设置库存属性 `ISG_GPU_CANDIDATE=1`。实际 GPU 热插拔、设备标签与驱动 ioctl 仍按实机清单验收。[系统服务](../../packaging/systemd/isgd.service) · [SELinux 策略](../../packaging/selinux/isg.te) · [udev 规则](../../packaging/udev/70-isg.rules) · [实机验收](../HARDWARE-ACCEPTANCE.md)

## ELF、源码与包标识

构建记录为 Rocky 8.10、glibc 2.28、GNU Rust/Cargo 1.100.1、GCC 8.5.0。Rust 目标为 `x86_64-unknown-linux-gnu`、`target-cpu=x86-64-v2`，由系统 GCC 链接，C/C++ 使用 `-march=x86-64 -mtune=generic`。构建前后均核对 Rust 输入，复用缓存按输入摘要分目录。有源码时门禁重算摘要，二进制 RPM 暂存阶段核对发行清单。独立计算与工程脚本对 98 项输入（两个根清单和完整 `crates/`）得到相同值。[构建入口](../../scripts/build-release.sh) · [输入摘要算法](../../scripts/rust_inputs.py)

| 对象 | SHA-256 |
| --- | --- |
| 正式构包与验收源码快照 | `234ab9a4acf56720ca046c017d974308fd9e593e471ee913bc57bd688afd9bf7` |
| Rust 编译输入 | `44f718fd6bc39469dccaeed65fa3f50f4b99d07fc95ef91ce4025c9152bd84ed` |
| 六文件发布归档（三个 ELF、构建记录、校验表、RPM） | `da40856e9db16d8aaf1c5a091c9ce96fdeecf8072c0ce10f3c69ed1fcb1fab7a` |
| `isgd` | `426cc82961b82c966a18c8aa165d28fa083a3dc49dccf69c990262ce2e56db8e` |
| `isgctl` | `03f90b7e1e3c30f691bf1264a9574b5d053733c25dd4ba6e23f985e207e2a2d9` |
| `isg-sim` | `28bd8d9f3e9762ad4168f9e836c62d99f8061469a172d561a8d02d402e5f164c` |
| `isg-0.1.0-1.el8.x86_64.rpm` | `9c7adc134ec5f778a4ea89989805ee8f3fb037466dba6b1690d78f209ff2371e` |
| Ubuntu 22.04 DEB | `9225006aa7d44dc7bb6a2c51f9a96341a1c142c41953a7e0193c136766f8a55a` |
| Ubuntu 24.04 DEB，用户态矩阵 | `c7919fbd91ba6904a8aacd855b5766c1d431d042d06155c04ff1071eb3ed07eb` |
| Ubuntu 24.04 DEB，整机独立构包 | `86e19c959c163fb026689adb9feb9cefa33a42281a7530a4705cdadbcba0366d` |
| Ubuntu 26.04 DEB | `d4dc87a86c02bf4bc7f995fa686f58f5b27631d9b73eba9e63361c911bfeffce` |

直接读取正式 ELF 的程序头、动态表与版本需求后，三件均为 ELF64 小端 x86-64，解释器均为 `/lib64/ld-linux-x86-64.so.2`，各自最高所需符号版本均为 **GLIBC_2.28**。未发现 RPATH、RUNPATH 或 RELR。共同的 `DT_NEEDED` 为 `ld-linux-x86-64.so.2`、`libc.so.6`、`libdl.so.2`、`libgcc_s.so.1`、`libm.so.6`、`libpthread.so.0`，只有 `isgd` 另需 `librt.so.1`。硬件后端通过 `dlopen` 以 `RTLD_LOCAL | RTLD_NOW` 打开 `libnvidia-ml.so.1`，再查功能入口。EL8 加载器的 `--list` 核对初始依赖闭包，驱动库与特定硬件的能力在实际调用时确定。[ELF 门禁](../../scripts/inspect-elf.py) · [NVML 加载实现](../../crates/isg-nvml-loader/src/lib.rs)

三件 ELF 均缺少 GNU ISA 等级属性。`NEEDED` 描述最低需求，`USED` 可包含运行时分派的可选实现，门禁对两类 v3/v4 声明均拒绝。属性缺失时，静态证据只能说明未发现超限声明。完整 Nehalem guest 中的实测补充验证了执行过的路径，保留了真实进程身份、信号与 `/proc/<pid>/exe` 语义，未执行分支仍有覆盖边界。EL9 系统最低为 v2，EL10 为 v3，故 EL10 上运行本发行件仍需 v3 主机。[x86-64 psABI 属性](https://gitlab.com/x86-psABIs/x86-64-ABI/-/raw/master/x86-64-ABI/dl.tex) · [QEMU CPU 对照](https://www.qemu.org/docs/master/system/qemu-cpu-models.html) · [Rocky 架构](https://docs.rockylinux.org/releases/) · [RHEL 9](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/9/html/considerations_in_adopting_rhel_9/ref_architectures_considerations-in-adopting-rhel-9) · [RHEL 10](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/pdf/considerations_in_adopting_rhel_10/index)

正式归档已独立复算，校验表四项均匹配。正常发行件通过后，五个反例均命中指定拒绝原因。第一项改变 ELF 字节触发 SHA-256 不符。其余四项重新生成校验表，分别触发 GLIBC 所需版本超限、v3 GNU property、`target-cpu=native` 和 Rust 源摘要不符。[拒绝测试](../../scripts/test-elf-rejections.py) · [v2 正例入口](../../scripts/check-v2.sh)

## 首轮失败与复测

- **Ubuntu 离线安装。** 22.04、24.04 的 APT 在 `--no-download` 下拒绝本地 DEB。离线入口改用 `dpkg -i` 后，三个 Ubuntu 均完成实际安装和清除。[包测试入口](../../scripts/test-package.sh)
- **最小安装的配置路径。** 文档过滤会省略 `/usr/share/doc/isg/sim.conf`。正式包将模板另行安装为普通数据 `/usr/share/isg/sim.conf`，文档副本可供兼容使用。Rocky 8 Enforcing 另以 `rpm -i --excludedocs` 验证普通模板逐字节正确、优先级 200 的策略模块已注册，卸包后两者均移除。首轮预验 RPM 的摘要为 `d9c2e2c7515209e767bdea8d0a3bb83c95aa6e786560b1db15b12cbbaab3e9ec`。重新打包前后逐字节确认三件 ELF、构建记录和校验表一致。[DEB](../../packaging/deb/build.sh) · [RPM](../../packaging/rpm/isg.spec)
- **EL 容器策略存储。** Rocky 8 首轮 `%post` 在 OverlayFS 替换旧策略目录时收到 `EXDEV`。DNF 输出已安装，门禁仍因模块缺失而失败。容器验收为 `/var/lib/selinux` 提供独立卷后，六个 RPM 用户态均完成模块注册、运行和移除。UBI 10 使用含 `for-x86_64` 的 BaseOS/AppStream 仓库 ID，8、9 使用各自镜像的仓库 ID。[UBI 入口](../../scripts/test-ubi.sh) · [Red Hat 仓库清单](https://access.redhat.com/kb/4238681)

## CI 与耗时边界

相同 Rust 输入的离线 workspace 测试覆盖 28 个测试程序和 9 组 rustdoc，166 项通过、0 失败、2 项默认忽略。需要 root 的属主测试另行通过，另一个默认忽略项是由测试显式调用的插件子进程。独立插件身份测试 6 项通过。全目标 Clippy 以 `-D warnings` 退出 0。

工作流定义了三台 Ubuntu 整机、三套 Rocky 用户态、三套 UBI 用户态和完整 Nehalem 虚拟机。完整 RHEL 8/9/10 依赖手动开启并提供相应自托管 runner。公开启动脚本固定 Rocky 镜像 SHA-256 和 `Nehalem-v1` CPU，在 guest 中用 Rocky 签名 RPM 安装验收工具。本轮记录来自上述本地整机与容器。GitHub Actions 远端未触发，Ubuntu 22.04、26.04 的本轮证据限于用户态。[CI 定义](../../.github/workflows/linux.yml) · [整机启动入口](../../scripts/run-v2-vm.sh) · [离线 RPM 准备](../../scripts/prepare-v2-rpms.sh)

上述耗时来自 QEMU TCG 环境。九行进程套件实测 11.744–28.072 秒，含装卸和验证的整行记录 53–283 秒。CI 的发行版任务超时 45 分钟、完整 RHEL 任务 60 分钟，v2 启动脚本给 guest 测试 35 分钟。这些是调度截止时间。项目本轮未设吞吐或响应时间 SLA，实测样本无法给出生产性能上界。
