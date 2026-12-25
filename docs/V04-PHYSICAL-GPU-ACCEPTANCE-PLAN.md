# ISG v0.4.0 实体 GPU（NVIDIA / AMD）分阶段验收方案

> **制定日期**：`2026-12-25`（JST，Asia/Tokyo）
> **验收基线**：正式发布标签 `v0.4.0`（提交 `d1ff6b9b783dd977ac7f215d55495eef3990ee88`，简称 `d1ff6b9`）
> **执行原则（原版 v0.4.0 基线优先）**：先在**未修改原版 `v0.4.0` 正式包**上分阶段采集实体 NVIDIA 与 AMD GPU 的只读遥测、授权 `vulkan_hardware` 计算基线与真实阻断／审计回执，完成脱敏归档后再评估任何发布后整改；严禁为凑通过而临时关闭 SELinux、篡改系统单元、绕过包权限检查，或拿模拟器／软件 Vulkan 记录替代实卡签收。

[NVIDIA 规格](V04-NVIDIA.md) · [AMD 规格](V04-AMD.md) · [GPU 与计算协议](V04-GPU-COMPUTE-SPEC.md) · [计算工作进程](V04-COMPUTE-WORKER.md) · [打包与安全基线](V04-PACKAGING.md) · [CLI 手册](V04-CLI.md) · [硬件验收总则](HARDWARE-ACCEPTANCE.md) · [发布后整改设计](V04-POST-RELEASE-REMEDIATION-DESIGN.md) · [0.4 交接与净室审计](audits/10-v04-handoff-and-cleanroom-audit.md)

## 目录

1. [验收原则、范围与跨厂商能力总览](#1-验收原则范围与跨厂商能力总览)
2. [共同前置基线与 v0.4.0 产物溯源](#2-共同前置基线与-v040-产物溯源)
3. [NVIDIA 实体 GPU 验收规程（Phase N0–N3）](#3-nvidia-实体-gpu-验收规程phase-n0n3)
   - [3.1 NVIDIA 102 项能力边界](#31-nvidia-102-项能力边界)
   - [3.2 Phase N0：驱动、内核模块、DRM 与 ICD 前置检查（零写入）](#32-phase-n0驱动内核模块drm-与-icd-前置检查零写入)
   - [3.3 Phase N1：只读枚举、绑定、遥测、DRM 与物理 vf.read 拒绝核验](#33-phase-n1只读枚举绑定遥测drm-与物理-vfread-拒绝核验)
   - [3.4 Phase N2：授权 vulkan_hardware 计算基线采证（原版 v0.4.0）](#34-phase-n2授权-vulkan_hardware-计算基线采证原版-v040)
   - [3.5 Phase N3：设备所有者授权的可逆写入验收与量化滞留护栏](#35-phase-n3设备所有者授权的可逆写入验收与量化滞留护栏)
4. [AMD 实体 GPU 验收规程（Phase A0–A2）](#4-amd-实体-gpu-验收规程phase-a0a2)
   - [4.1 纯 AMD 宿主机兼容性与 34 项能力边界](#41-纯-amd-宿主机兼容性与-34-项能力边界)
   - [4.2 Phase A0：图形栈、ppfeaturemask、渲染节点与 ICD 前置核查（零写入）](#42-phase-a0图形栈ppfeaturemask渲染节点与-icd-前置核查零写入)
   - [4.3 Phase A1：只读遥测、OverDrive 回读、DRM 与 amd.tuning.write 硬拒核验](#43-phase-a1只读遥测overdrive-回读drm-与-amdtuningwrite-硬拒核验)
   - [4.4 Phase A2：授权 RADV / Vulkan 计算基线采证（原版 v0.4.0）](#44-phase-a2授权-radv--vulkan-计算基线采证原版-v040)
   - [4.5 AMD 硬件拓扑分组实测对照（RDNA2/3/4、CDNA、APU）](#45-amd-硬件拓扑分组实测对照rdna234cdnaapu)
5. [脱敏门禁与标准化验收回执规范（physical-gpu-receipt.v1）](#5-脱敏门禁与标准化验收回执规范physical-gpu-receiptv1)
   - [5.1 隐私与脱敏检查清单（入库前强制门禁）](#51-隐私与脱敏检查清单入库前强制门禁)
   - [5.2 标准化 JSON 回执模式与校验不变量](#52-标准化-json-回执模式与校验不变量)
   - [5.3 JSON 回执模板示例（合成占位模板，非实测数据）](#53-json-回执模板示例合成占位模板非实测数据)
   - [5.4 配套 Markdown 验收报告模板](#54-配套-markdown-验收报告模板)
6. [只读 Linux 采集脚本与回执自动校验门禁](#6-只读-linux-采集脚本与回执自动校验门禁)
   - [6.1 只读溯源与脱敏硬件／驱动探针](#61-只读溯源与脱敏硬件驱动探针)
   - [6.2 只读工作进程资源与退出延迟采样器](#62-只读工作进程资源与退出延迟采样器)
   - [6.3 只读 SELinux ausearch 与 auditctl 审计窗口采集器](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器)
   - [6.4 只读 v0.4 帧式 JSON-RPC 调优探针](#64-只读-v04-帧式-json-rpc-调优探针)
   - [6.5 回执模式与隐私泄漏自动门禁](#65-回执模式与隐私泄漏自动门禁)

---

## 1. 验收原则、范围与跨厂商能力总览

`v0.4.0`（提交 `d1ff6b9`）发布前完成了托管 CI、源码级净室审计以及修复前 RC（`42792ff`）上的四机软件／模拟回归，但发布证据包 `evidence/release/verified.json` 中的 `physical_gpu` 仍处于 `"pending"` 状态（详见 [0.4 交接与净室审计](audits/10-v04-handoff-and-cleanroom-audit.md)）。本方案定义面向实体 Linux GPU 宿主机的可复现、分阶段、隐私安全的现场验收规程，核心约束如下：

1. **原版 v0.4.0 基线优先**：第一轮实体机采证必须在**未修改的正式版 `v0.4.0`（`d1ff6b9`）安装包**上执行，完整记录通过项与阻断项的原始证据（包括 SELinux `USER_AVC`/`AVC`、Vulkan ICD 沙箱行为、工作进程真实 `VmHWM`/`VmRSS`/`Threads` 及 `65536`/`65539` 尾批时间戳对比），为 [发布后整改设计](V04-POST-RELEASE-REMEDIATION-DESIGN.md) 提供实机依据。任何代码修复或策略调整均须在原版实机基线回执归档之后再行评估与复测。
2. **风险分级递进**：所有宿主机先完成零硬件写入的溯源与只读验收（N0–N1 / A0–A1）；再经设备所有者明确授权，在原版 `v0.4.0` 上执行 `vulkan_hardware` 计算基线（N2 / A2）；最后仅对 NVIDIA 实体卡且在持卡者明确知悉量化回滚风险并备妥人工恢复手段时，才可选执行可逆写入验收（N3）。
3. **证据独立、如实留白**：实体 GPU 验收回执按 `physical-gpu-receipt.v1` 独立归档，**不得覆盖**历史 RC `42792ff` 的 `evidence/matrix-summary.json` 或 `evidence/coverage-136.json` 源码对照清单；未执行项目必须在 `unexecuted_items` 中逐项登记为 `not_run`，缺失或不可用的传感器通道必须保持 `null` 而不得伪造为 `0`。
4. **物理写入永久红线**：`evidence/coverage-136.json` 中跨平台 136 项映射的 **9 项 `simulated_control`**（NVIDIA 精确 256 点 V/F 读写 3 项，序号 `25, 29, 84`；AMD OverDrive 调优写入 6 项，序号 `7, 31, 32, 34, 35, 36`）在实体硬件上**一律保持 `unsupported`（`-32004`）**，不得以模拟器或标量近似结果替代实卡写入签收。

| 维度 | NVIDIA 实体机（102 项映射） | AMD 实体机（34 项映射） |
| --- | --- | --- |
| 守护进程遥测后端 | `nvml`（[V04-NVIDIA.md](V04-NVIDIA.md)） | `amdgpu-sysfs`（[V04-AMD.md](V04-AMD.md)） |
| 显示连接器子集 | `drm-sysfs`（受 `nvidia-drm.modeset` 影响） | `drm-sysfs`（覆盖多卡、DP MST 与无头／CDNA） |
| 绑定 `uuid` 语义 | 非空 `GPU-...`（与 `nvidia-smi` 一致） | 恒为 `null`（纯 PCI BDF + `generation` 校验） |
| 只读调优 RPC 预期 | `vf.read` 实体返回 `-32004` `unsupported` | `amd.tuning.read` 完整 OD+5 点曲线返回 `simulated=false`，否则 `-32004` |
| 物理调优写入预期 | `vf.write` 授权账号恒拒 `-32004`（只读账号先返回 `-32003`）；`accept --hardware` 仅限 N3 护栏内可选 | `amd.tuning.write` 授权账号恒拒 `-32004`（只读账号先返回 `-32003`，零 sysfs 改动）；`accept --hardware` 记 **N/A** |
| 计算工作进程后端 | 授权采集 `vulkan_hardware`（重点观测专有 ICD 与 `renderD*`/MDWE 沙箱） | 授权采集 `vulkan_hardware`（RADV/ACO、多 ICD 冲突、ReBAR/UMA 与 Enforcing 审计） |

---

## 2. 共同前置基线与 v0.4.0 产物溯源

所有 NVIDIA 与 AMD 实体宿主机在进入各自厂商阶段（Phase N0 / Phase A0）前，必须统一完成以下**零硬件写入**的包体溯源与系统边界核查。全部原始日志与临时文件须置于操作者私有本地目录（`umask 077`），不直接写入公开仓库。

### 2.1 核对官方 `v0.4.0`（`d1ff6b9`）正式包 SHA-256

将已上传至宿主机（例如 `/mnt`）或本地暂存目录的正式包与发布清单 `SHA256SUMS`（清单自身 SHA-256 为 `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9`）逐字节核对：

| 发行版目标 | 正式核心包 / 桌面包名 | 官方 `v0.4.0`（`d1ff6b9`）SHA-256 |
| --- | --- | --- |
| Rocky / EL 8/9/10 核心 | `isg-0.4.0-1.el8.x86_64.rpm` | `a623dd40a637d75a1f28b98c5e895a284c1118d08041ad012226ce72aaa8952d` |
| Rocky / EL 8/9/10 桌面 | `isg-gui-0.4.0-1.el8.x86_64.rpm` | `bc450cedea5e3f4372a773ae672ae9f17a63d6840d51261d68e5acefa994eeb4` |
| Ubuntu 22.04 核心 | `isg_0.4.0-1_ubuntu22.04_amd64.deb` | `20ebead747bbc5f27dddcfcc6e2add798f77a255814c65ee89291bf3e762b3a3` |
| Ubuntu 24.04 / 26.04 核心 | `isg_0.4.0-1_ubuntu{24,26}.04_amd64.deb` | `b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e` |
| Ubuntu 22.04 / 24.04 / 26.04 桌面 | `isg-gui_0.4.0-1_ubuntu{22,24,26}.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` |

```sh
umask 077
WORKDIR=$(mktemp -d ./isg-gpu-accept.XXXXXXXX)
cd "$WORKDIR"

# 1) 若本地保留了安装包目录，先用官方 SHA256SUMS 逐字节核验
# sha256sum -c "$PKG_DIR/SHA256SUMS" --ignore-missing

# 2) 校验已安装包版本、包数据库完整性与核心二进制摘要（RPM / DEB 二选一）
if command -v rpm >/dev/null 2>&1; then
    rpm -q --qf '%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}\n' isg isg-gui 2>&1 | tee pkg-versions.txt
    rpm -qV isg 2>&1 | tee pkg-verify.txt
else
    dpkg-query -W -f='${Package}_${Version}_${Architecture}\t${Status}\n' isg isg-gui 2>&1 | tee pkg-versions.txt
    dpkg --verify isg 2>&1 | tee pkg-verify.txt
fi
sha256sum /usr/sbin/isgd /usr/bin/isgctl /usr/libexec/isg/isg-compute-worker 2>&1 | tee installed-elf-sha256.txt
isgctl --version | tee isgctl-version.txt

# 3) 记录基础系统、systemd、SELinux 模式与单元上下文（只读）
{
    echo "=== OS & KERNEL ==="
    cat /etc/os-release
    uname -a
    systemctl --version | head -n 2
    echo "=== SELINUX ==="
    if command -v getenforce >/dev/null 2>&1; then
        getenforce
        sestatus
        sudo semodule -lfull 2>/dev/null | grep -E '\bisg\b|\bisg_v02_nss\b' || true
        ls -ldZ /run/isg /run/isg/isgd.sock /run/isg-compute /run/isg-compute/worker.sock \
            /usr/libexec/isg/isg-compute-worker /usr/lib/systemd/system/isg-compute@.service 2>&1 || true
    else
        echo "selinux-tools-absent"
    fi
    echo "=== SERVICE STATUS ==="
    systemctl --no-pager status isgd.service isg-compute.socket || true
} | tee host-provenance.txt
```

### 2.2 跨厂商共同安全与打包硬边界

在开始任何压测前，操作者须知悉以下已固化在 `v0.4.0` 正式包中的安全边界（详见 [打包与安全基线](V04-PACKAGING.md) 与 [计算工作进程](V04-COMPUTE-WORKER.md)）：

1. **`isg-compute` 属组锁定**：`packaging/systemd/isg-compute@.service:11` 仅配置 `SupplementaryGroups=render`，并仅以字面路径放行 `/dev/dri/renderD128` 至 `/dev/dri/renderD191`（`PrivateDevices=yes`、`DevicePolicy=closed`）。`packaging/rpm/isg.spec:189-194` 与 `packaging/deb/postinst:52-57` 会在安装与升级时**严格拒绝** `isg-compute` 拥有 `isg-compute` 和 `render` 以外的任何附加组。若宿主机 `/dev/dri/renderD*` 属组为 `video`（而非 `render`）或节点编号超出 `renderD191`，**禁止手工将 `isg-compute` 加入 `video` 组**，须如实记录为环境阻断项并在计算阶段捕获真实返回。
2. **CLI 与帧式 JSON-RPC 分工**：原版 `v0.4.0` 的 `isgctl` 提供 `whoami`、`telemetry gpu`、`probe-caps`、`status`、`stress start/status/cancel`、`accept --hardware`（仅 NVML）与 `reset`，**不提供** `amd-tuning` 或 `vf read` 子命令；`gpu.inventory`、`vf.read`、`amd.tuning.read` 与 `amd.tuning.write` 须按 `crates/isg-protocol/src/rpc.rs:148-176`（**4 字节大端无符号长度前缀 + `1..=65536` 字节 UTF-8 JSON-RPC 2.0 载荷**）通过 `/run/isg/isgd.sock` 调用（见 [GPU 与计算协议](V04-GPU-COMPUTE-SPEC.md) 及 [第 6.4 节](#64-只读-v04-帧式-json-rpc-调优探针)）。
3. **三类内存与工作量预算必须严格区分**：`expected_min_work <= 2^30` 字（对应 4 GiB 逻辑流工作量上限）、工作进程内部 4 个 Vulkan 缓冲区的总分配上限 `MAX_ALLOCATED = 8 MiB`（`crates/isg-compute-worker/src/buffers.rs:12`），以及加载 `libvulkan.so.1` 与厂商驱动 ICD 后的**真实进程 `VmHWM` / `VmRSS` / `Threads`**，三者不可混为一谈。所有计算阶段必须配合 [第 6.2 节采样器](#62-只读工作进程资源与退出延迟采样器) 实测真实进程占用。
4. **隐私前置要求**：完成字段采集后，须通过 [第 6.1 节探针](#61-只读溯源与脱敏硬件驱动探针) 与 [第 6.5 节门禁](#65-回执模式与隐私泄漏自动门禁) 生成并校验脱敏回执，严禁把原始主机名、GPU UUID、完整 PCI BDF、序列号、IP 地址或个人目录路径写入共享回执。

---

## 3. NVIDIA 实体 GPU 验收规程（Phase N0–N3）

本节面向安装**未修改正式版 `v0.4.0`（`d1ff6b9`）**的 Linux 实体 NVIDIA 宿主机，按 N0（驱动与设备前置检查）→ N1（只读遥测／DRM／`vf.read` 拒写）→ N2（授权 `vulkan_hardware` 计算基线）→ N3（可选、经持卡者明确授权且受护栏保护的可逆写入）顺序推进。

### 3.1 NVIDIA 102 项能力边界

在发布证据包 `evidence/coverage-136.json` 的 136 项跨平台映射中，NVIDIA 占 **102 项**：

| 处置分类（`disposition`） | 数量 | 对应源码路径 | `v0.4.0` 实体机边界 |
| --- | ---: | --- | --- |
| `no_equivalent_contract` | 55 | `docs/V04-GPU-COMPUTE-SPEC.md` | 无等价公开硬件契约，保持不可用／不支持 |
| `capability_gated_read` | 20 | `crates/isg-nvml-hal/src/sensors.rs` | 按卡与驱动能力逐项只读采集，缺省返回 `unavailable`/`unsupported` |
| `bounded_existing_control` | 11 | `crates/isg-nvml-hal/src/real.rs` | 8 项风扇 + 3 项标量／功率受护控制；待实卡签收（须遵守 N3 量化护栏） |
| `display_subset` | 7 | `crates/isgd/src/drm_display04.rs` | 绑定 PCI 下 `/sys/.../drm` 连接器状态只读子集 |
| `lifecycle_identity` | 4 | `crates/isgd/src/gpu04.rs` | 枚举、PCI 绑定、驱动身份与会话生命周期 |
| **`simulated_control`** | **3** | `crates/isg-nvml-hal/src/vf_cache.rs` | 精确 256 点 V/F 读写（序号 `25, 29, 84`）仅限模拟器；**实体机保持 `unsupported`** |
| `telemetry_subset` | 2 | `crates/isg-nvml-hal/src/sensors.rs` | 仅暴露可归属的公开板级功耗／传感器读数 |

### 3.2 Phase N0：驱动、内核模块、DRM 与 ICD 前置检查（零写入）

完成 [第 2.1 节](#21-核对官方-v040d1ff6b9正式包-sha-256) 的共同溯源后，执行以下 NVIDIA 专属只读环境采集：

```sh
# 1) 驱动分支（核对 535 / 570 / 620+，对应 crates/isg-nvml-hal/src/abi.rs:1-4）、卡型号、UUID、PCI BDF 与 VBIOS
nvidia-smi -q > nvidia-smi-q.txt
nvidia-smi --query-gpu=index,uuid,pci.bus_id,name,driver_version,vbios_version,power.limit,power.default_limit,power.min_limit,power.max_limit,enforced.power.limit \
    --format=csv | tee nvidia-smi-summary.csv

# 2) 内核模块形态（open kernel modules vs proprietary）与 nvidia-drm.modeset
{
    echo "=== /proc/driver/nvidia/version ==="
    cat /proc/driver/nvidia/version 2>&1 || true
    echo "=== modinfo nvidia ==="
    modinfo -F filename,version,license nvidia 2>&1 || true
    echo "=== loaded modules ==="
    lsmod | grep -E '^(nvidia|nouveau)' || true
    echo "=== nvidia_drm parameters ==="
    for p in modeset fbdev; do
        printf 'nvidia_drm.%s=' "$p"
        cat "/sys/module/nvidia_drm/parameters/$p" 2>&1 || true
    done
    echo "=== /proc/devices (char-nvidia-frontend major 195) ==="
    grep -i nvidia /proc/devices || true
} | tee nvidia-kernel-flavor.txt

# 3) /dev/nvidia* 与 /dev/dri/* 权限、属组、SELinux 标签及 Vulkan ICD 清单
{
    echo "=== id isg-compute ==="
    id isg-compute
    echo "=== /dev/nvidia* ==="
    ls -lZ /dev/nvidia* /dev/nvidia-caps/* 2>&1 || true
    echo "=== /dev/dri/* ==="
    ls -lZ /dev/dri/card* /dev/dri/renderD* 2>&1 || true
    echo "=== Vulkan ICD manifests ==="
    ls -laZ /usr/share/vulkan/icd.d/ /etc/vulkan/icd.d/ 2>&1 || true
    for f in /usr/share/vulkan/icd.d/*.json /etc/vulkan/icd.d/*.json; do
        [ -e "$f" ] || continue
        echo "--- $f ---"
        cat "$f"
    done
    echo "=== ldconfig NVML & Vulkan ==="
    ldconfig -p | grep -E 'libnvidia-ml\.so\.1|libvulkan\.so\.1' || true
} | tee device-and-icd.txt
```

**N0 关键前置判定点**：
1. **`isgd.service` 启动时序**：`packaging/systemd/isgd.service:28` 使用 `DeviceAllow=char-nvidia-frontend rw`（启动时自 `/proc/devices` 解析字符设备主号 195）。若 `nvidia` 内核模块在 `isgd.service` 启动之后才加载，需先重启 `isgd.service` 再进入 Phase N1。
2. **`nvidia-drm.modeset` 与 DRM 节点**：`crates/isgd/src/drm_display04.rs:67-137` 读取 `/sys/bus/pci/devices/<bdf>/drm/card*/card*-*/{status,enabled}`。若 `nvidia-drm.modeset=N/0`，需在 N1 如实记录 DRM 连接器状态缺失／为空，不得臆断为代码故障。
3. **`/dev/dri/renderD*` 与多 ICD 检查**：核对渲染节点属组（须遵循 [第 2.2 节](#22-跨厂商共同安全与打包硬边界) 禁加 `video` 组约束）以及是否存在 `nvidia_icd.json` 与 Mesa NVK／llvmpipe 共存。

### 3.3 Phase N1：只读枚举、绑定、遥测、DRM 与物理 vf.read 拒绝核验

在 Rocky / EL Enforcing 主机上，开始 N1 前先按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 记录起始审计窗口与 `auditctl -s` `lost` 基数。

#### N1.1 权限分离：`whoami`（普通用户 vs `isg-admin`／root）与只读拒写

```sh
export ISG_SOCKET=/run/isg/isgd.sock
sudo systemctl start isgd.service

# 1) 普通非 isg-admin 用户（须返回 sim_mode=false, can_write=false, effective_role="monitor"）
isgctl --json whoami | tee whoami-readonly.json

# 2) isg-admin 成员（重新登录后）或 root（须返回 sim_mode=false, can_write=true, effective_role="administrator"）
sudo isgctl --json whoami | tee whoami-admin.json
```

#### N1.2 `telemetry gpu`、`gpu.inventory` 与目标 BDF 选定

`isgctl telemetry gpu` 在多卡响应超过 64 KiB 帧上限时会自动降级为 `gpu.inventory` + 逐卡 `gpu.observations`。为显式验证 `gpu.inventory` 公开只读 RPC（`readings` 为空数组），按 4 字节大端定长协议直接查询 `/run/isg/isgd.sock`：

```sh
# 1) 全量只读遥测与 v0.3 能力／状态基线
isgctl --json telemetry gpu > telemetry-gpu-all.json
isgctl --json probe-caps > probe-caps-all.json
isgctl --json status > status-all.json

# 2) 直接调用只读 RPC `gpu.inventory`
python3 -B - <<'PY' | tee gpu-inventory.json
import json, os, socket, struct

sock_path = os.environ.get("ISG_SOCKET", "/run/isg/isgd.sock")
req = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "gpu.inventory",
    "params": {"device": None, "require_sim": False},
}
payload = json.dumps(req, separators=(",", ":")).encode("utf-8")
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.settimeout(10.0)
    s.connect(sock_path)
    s.sendall(struct.pack(">I", len(payload)) + payload)
    hdr = b""
    while len(hdr) < 4:
        chunk = s.recv(4 - len(hdr))
        if not chunk:
            raise EOFError("short header")
        hdr += chunk
    (length,) = struct.unpack(">I", hdr)
    assert 1 <= length <= 65536, f"invalid frame length {length}"
    body = b""
    while len(body) < length:
        chunk = s.recv(length - len(body))
        if not chunk:
            raise EOFError("short body")
        body += chunk
print(json.dumps(json.loads(body.decode("utf-8")), indent=2))
PY

# 3) 从清单选取目标 NVIDIA 卡的完整小写 PCI BDF（多卡时禁止依赖默认选卡）
bdf=$(python3 -B -c '
import json
inv = json.load(open("gpu-inventory.json", encoding="utf-8"))["result"]
nv = [d for d in inv["devices"] if d["binding"]["vendor"] == "nvidia"]
assert nv, "no NVIDIA GPU in gpu.inventory"
print(nv[0]["binding"]["bdf"])
')
echo "Selected NVIDIA BDF: $bdf"

# 4) 按选定 BDF 做单卡只读核对
isgctl --json telemetry gpu --device "$bdf" > telemetry-gpu-selected.json
isgctl --json probe-caps --device "$bdf" > probe-caps-selected.json
isgctl --json status --device "$bdf" > status-selected.json

# 5) 在普通非 isg-admin 账号下验证写拒绝（须非零退出并报权限错误 -32003，且无计算工作进程拉起）
# isgctl --json stress start --device "$bdf" --workload vram --expected-min-work 65536 --timeout-ms 5000 --seed 1 2>&1 | tee stress-start-readonly-denied.json || true
```

#### N1.3 自动断言：绑定一致性、NVML PCIe 单位规则与 DRM 连接器交叉核对

```sh
python3 -B - "$bdf" <<'PY' | tee n1-assertions.txt
import json, pathlib, sys

bdf = sys.argv[1]
inv = json.load(open("gpu-inventory.json", encoding="utf-8"))["result"]
obs = json.load(open("telemetry-gpu-selected.json", encoding="utf-8"))
caps = json.load(open("probe-caps-selected.json", encoding="utf-8"))

assert inv["simulated"] is False, f"expected simulated=false in inventory, got {inv['simulated']}"
assert obs["simulated"] is False, f"expected simulated=false in telemetry, got {obs['simulated']}"
assert caps["mode"] == "nvml", f"expected probe-caps mode=nvml, got {caps['mode']}"

# 1) gpu.inventory readings 必须为空，且 BDF / UUID / generation 与 telemetry、probe-caps 一致
inv_dev = [d for d in inv["devices"] if d["binding"]["bdf"] == bdf]
assert len(inv_dev) == 1, f"expected 1 inventory match for {bdf}, got {len(inv_dev)}"
assert inv_dev[0]["readings"] == [], "gpu.inventory must not include sensor readings"
assert inv_dev[0]["provider"] == "nvml"

dev = obs["devices"][0]
b = dev["binding"]
assert b == inv_dev[0]["binding"], "binding mismatch between gpu.inventory and gpu.observations"
assert b["vendor"] == "nvidia"
assert isinstance(b["uuid"], str) and b["uuid"].startswith("GPU-"), f"unexpected uuid: {b['uuid']}"
assert isinstance(b["generation"], int) and b["generation"] >= 1
assert caps["devices"][0]["identity"]["bdf"] == bdf
assert caps["devices"][0]["identity"]["uuid"] == b["uuid"]
print(f"OK binding: bdf={b['bdf']} uuid={b['uuid']} generation={b['generation']} driver={caps['devices'][0]['driver']}")

# 2) NVML PCIe 单位规则（crates/isg-nvml-hal/src/gpu_observation.rs:5-38, docs/V04-NVIDIA.md）
pcie = {r["key"]["metric"]: r for r in dev["readings"] if r["key"]["channel_id"] == "pcie"}
for direction in ("transmit", "receive"):
    raw = pcie.get(f"{direction}_native")
    gb_s = pcie.get(f"{direction}_gb_s")
    assert raw is not None and gb_s is not None, f"missing pcie {direction} metrics: {list(pcie)}"
    assert raw["key"]["unit"] == "KB/s", f"expected raw KB/s, got {raw['key']['unit']}"
    assert gb_s["key"]["unit"] == "GB/s", f"expected GB/s, got {gb_s['key']['unit']}"
    assert gb_s["value"] is None, f"NVML KB/s must NOT synthesize {direction}_gb_s: {gb_s}"
    if raw["status"] == "ok":
        assert gb_s["status"] == "unavailable", f"expected unavailable on ok raw KB/s, got {gb_s['status']}"
        assert gb_s["collected_at_mono_ns"] is None and gb_s["time_basis"] == "unknown"
    print(f"OK pcie.{direction}: native=({raw['value']} {raw['key']['unit']}, {raw['status']}) -> gb_s=(null, {gb_s['status']})")

# 3) 缺失传感器不得伪造 0（ok 状态必有非空值；非 ok 且 nvml 物理后端不得携带数值）
bad_null = [r for r in dev["readings"] if r["status"] == "ok" and r["value"] is None]
assert not bad_null, f"ok reading with null value: {bad_null}"
non_ok_with_val = [r for r in dev["readings"] if r["status"] != "ok" and r["value"] is not None]
assert not non_ok_with_val, f"non-ok physical reading with fabricated value: {non_ok_with_val}"
print("OK non-ok readings carry null values only.")

# 4) DRM 连接器状态（crates/isgd/src/drm_display04.rs）交叉核对 /sys
drm_readings = [r for r in dev["readings"] if r["key"]["provider"] == "drm-sysfs"]
print(f"INFO drm-sysfs reading count: {len(drm_readings)}")
for r in drm_readings:
    print(f"  drm: {r['key']['channel_id']}.{r['key']['metric']} = {r['value']} ({r['status']})")
sys_drm = pathlib.Path(f"/sys/bus/pci/devices/{bdf}/drm")
if sys_drm.is_dir():
    for card in sorted(sys_drm.glob("card[0-9]*")):
        for conn in sorted(card.glob(f"{card.name}-*")):
            st = (conn / "status").read_text().strip() if (conn / "status").is_file() else "missing"
            en = (conn / "enabled").read_text().strip() if (conn / "enabled").is_file() else "missing"
            print(f"  sysfs: {conn.name} status={st} enabled={en}")
else:
    print(f"  sysfs: {sys_drm} not present (check nvidia-drm.modeset)")
PY
```

将 `n1-assertions.txt` 中的 `bdf`、`uuid` 与 `driver` 同 `nvidia-smi-summary.csv` 逐项人工核对（注意 `nvidia-smi` 输出 8 位域前缀如 `00000000:01:00.0`，ISG 规范化为标准 4 位域小写 `0000:01:00.0`），并再次执行 `gpu.inventory` 确认稳定态下 `generation` 保持不变。

#### N1.4 实体 `vf.read` 必须返回 `-32004`（`unsupported`，零写入）

`isgctl` 的 `vf` 子命令在 `v0.4.0` 中仅提供离线编辑与 v0.3 标量近似 `preview`/`plan`/`apply`，因此直接通过公开套接字调用只读 JSON-RPC `vf.read` 验证实体 NVML 后端对 `"current"` 与 `"base"` 两张表的精确 V/F 拒绝契约（`crates/isg-nvml-hal/src/lib.rs:43-54`、`crates/isg-protocol/src/rpc.rs:289`）：

```sh
python3 -B - "$bdf" <<'PY' | tee vf-read-physical.json
import json, os, socket, struct, sys

bdf = sys.argv[1]
sock_path = os.environ.get("ISG_SOCKET", "/run/isg/isgd.sock")
inv = json.load(open("gpu-inventory.json", encoding="utf-8"))["result"]
binding = next(d["binding"] for d in inv["devices"] if d["binding"]["bdf"] == bdf)

def rpc(method, params, req_id):
    payload = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params},
                         separators=(",", ":")).encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(10.0)
        s.connect(sock_path)
        s.sendall(struct.pack(">I", len(payload)) + payload)
        hdr = b""
        while len(hdr) < 4:
            chunk = s.recv(4 - len(hdr))
            if not chunk:
                raise EOFError("short header")
            hdr += chunk
        (length,) = struct.unpack(">I", hdr)
        assert 1 <= length <= 65536, f"invalid frame length {length}"
        body = b""
        while len(body) < length:
            chunk = s.recv(length - len(body))
            if not chunk:
                raise EOFError("short body")
            body += chunk
        return json.loads(body.decode("utf-8"))

results = {}
for idx, table in enumerate(("current", "base"), start=1):
    resp = rpc("vf.read", {"binding": binding, "domain": "graphics", "table": table, "require_sim": False}, idx)
    err = resp.get("error")
    assert err is not None and err.get("code") == -32004, f"expected -32004 unsupported for vf.read {table}, got {resp}"
    results[table] = resp
print(json.dumps(results, indent=2))
PY

# 同步核对 probe-caps 中声明的 V/F 能力键均为 unsupported（crates/isg-nvml-hal/src/real.rs:345-354）
python3 -B -c '
import json
caps = json.load(open("probe-caps-selected.json", encoding="utf-8"))["devices"][0]["capabilities"]
for k in ("vf.graphics.current", "vf.graphics.base", "vf.graphics.write"):
    v = caps.get(k, "")
    assert v.startswith("unsupported:"), f"unexpected {k}={v!r}"
    print(f"OK {k} = {v}")
'
```

最后按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 结束 N1 审计窗口，确认整个 Phase N1 期间 `isgd_t` 的 `AVC` = 0、`USER_AVC` = 0 且 `audit_lost` = 0。

### 3.4 Phase N2：授权 vulkan_hardware 计算基线采证（原版 v0.4.0）

**前提**：获设备所有者明确授权；使用 `isg-admin`（重新登录后）或 `root` 账号；目标 GPU 空闲且无活跃试用／扫描；**保持 `v0.4.0` 原版 unit、SELinux 策略与二进制完全未改动**。本阶段不修改任何时钟、功耗或风扇硬件设置。

#### N2.1 审计锚点与工作进程资源采样准备

在开始压测前：
1. 在独立只读终端按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 记录 N2 审计起始窗口与 `PHASE_N2_ISO=$(date '+%Y-%m-%d %H:%M:%S')`。
2. 对每次压测启动 [第 6.2 节只读工作进程采样器](#62-只读工作进程资源与退出延迟采样器)，持续记录 `VmHWM`、`VmRSS`、`Threads`、`exit_latency_ms` 与 cgroup v2 `MemoryPeak`（除 `65536`/`65539` 外，建议另用持续 1–3 秒的较大 `expected_min_work` 采集稳态峰值）。

#### N2.2 执行 `vram`（`65536` 与 `65539`）、`interconnect` 与 `cancel` 基线采证

```bash
start_stress() {
    local label="$1" wl="$2" work="$3" timeout_ms="$4" seed="$5"
    local start_out="stress-${label}-start.json"
    if ! isgctl --json stress start --device "$bdf" --workload "$wl" \
        --expected-min-work "$work" --timeout-ms "$timeout_ms" --seed "$seed" > "$start_out"; then
        echo "ERROR: stress start failed for ${label}:" >&2
        cat "$start_out" >&2
        return 1
    fi
    python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or type(d.get("run_id")) is not int:
    sys.stderr.write(f"ERROR: invalid stress start payload: {d}\n")
    raise SystemExit(2)
print(d["run_id"])
' "$start_out"
}

poll_stress() {
    local label="$1"
    local run_id="$2"
    local max_polls="${3:-600}"   # 600 * 0.1s = 60s 上限（大于 30s timeout_ms）
    local out="stress-${label}-final.json"
    local i done_flag
    for ((i = 1; i <= max_polls; i++)); do
        if ! isgctl --json stress status --device "$bdf" --run-id "$run_id" > "$out"; then
            echo "ERROR: stress status failed for ${label} (run_id=${run_id}):" >&2
            cat "$out" >&2
            return 1
        fi
        if ! done_flag=$(python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or "termination_reason" not in d:
    sys.stderr.write(f"ERROR: invalid stress status payload: {d}\n")
    raise SystemExit(2)
print("1" if d["termination_reason"] is not None else "0")
' "$out"); then
            return 1
        fi
        if [ "$done_flag" = "1" ]; then
            cat "$out"
            return 0
        fi
        sleep 0.1
    done
    echo "ERROR: poll_stress timed out after ${max_polls} polls for ${label} (run_id=${run_id})" >&2
    cat "$out" >&2
    return 1
}

(
    set -euo pipefail

    # 1) VRAM 精确单批倍数（65536 = MAX_BATCH_WORDS，无 3-word 尾批，验证 GiB/s 2^30）
    run_v65536=$(start_stress "vram-65536" vram 65536 30000 17)
    poll_stress "vram-65536" "$run_v65536"

    # 2) VRAM 含 3-word 尾批（65539 = 65536 + 3，对比观察 vram_gib_s 是否为 null 或出现尾批耗时偏斜）
    run_v65539=$(start_stress "vram-65539" vram 65539 30000 17)
    poll_stress "vram-65539" "$run_v65539"

    # 3) Interconnect（65536 与 65539，验证十进制 GB/s 10^9 与 host_round_trip）
    run_ic65536=$(start_stress "ic-65536" interconnect 65536 30000 19)
    poll_stress "ic-65536" "$run_ic65536"

    run_ic65539=$(start_stress "ic-65539" interconnect 65539 30000 19)
    poll_stress "ic-65539" "$run_ic65539"

    # 4) 取消与“关闭 CLI 不等于取消任务”验证（若前面因沙箱阻断立即终止，同样完整记录返回）
    run_cancel=$(start_stress "cancel" interconnect 67108864 30000 23)
    sleep 0.2
    # 启动命令对应的 CLI 进程早已退出，使用新进程查询并请求取消
    if ! isgctl --json stress status --device "$bdf" --run-id "$run_cancel" > stress-cancel-mid.json; then
        cat stress-cancel-mid.json >&2
        exit 1
    fi
    if ! isgctl --json stress cancel --device "$bdf" --run-id "$run_cancel" > stress-cancel-req.json; then
        cat stress-cancel-req.json >&2
        exit 1
    fi
    poll_stress "cancel" "$run_cancel"
)
```

#### N2.3 必采的四项原版 `v0.4.0` 基线诊断与判定标准

执行完 N2.2 后，立即保存服务日志、按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 汇总 SELinux 审计窗口，并复算带宽与字节数：

```sh
sudo journalctl -u 'isg-compute@*' -u isg-compute.socket -u isgd.service \
    --since "$PHASE_N2_ISO" --no-pager > n2-journal.txt

python3 -B - <<'PY' | tee n2-summary.txt
import json, pathlib

for name in ("vram-65536", "vram-65539", "ic-65536", "ic-65539", "cancel"):
    p = pathlib.Path(f"stress-{name}-final.json")
    if not p.exists():
        continue
    d = json.load(p.open(encoding="utf-8"))
    m = d.get("measurement")
    recalc = None
    if m and m.get("elapsed_ns"):
        if d["workload"] == "vram":
            recalc = (m["bytes"] / (m["elapsed_ns"] / 1e9)) / (2**30)
        else:
            recalc = (m["bytes"] / (m["elapsed_ns"] / 1e9)) / 1e9
    print(f"{name:10s}: simulated={d['simulated']} backend={d['backend']} "
          f"reason={d['termination_reason']} passed={d['passed']} "
          f"work={d['completed_work']}/{d['expected_min_work']} err={d['data_errors']} "
          f"vram_gib_s={d['vram_gib_s']} interconnect_gb_s={d['interconnect_gb_s']} "
          f"measurement={m} recalc={recalc}")
PY
```

| 观测维度 | 关联原版 `v0.4.0` 位置 | 现场必须记录并证明的内容 |
| --- | --- | --- |
| **1. SELinux Enforcing `RefUnit` `USER_AVC`** | `crates/isgd/src/stress_physical04.rs:296-299` vs `packaging/selinux/isg.te:243` | 检查审计窗口是否出现 `scontext=...:isgd_t` 对 `tcontext=...:isg_compute_unit_t`、`tclass=service`、操作 **`start`** 的 `USER_AVC` 拒绝（`isg.te:243` 仅授予 `{ status stop }`，而 systemd `RefUnit` 检查 `start` 权限）；同时记录任何 `isg_compute_t` AVC（如 `xserver_misc_device_t`、`tmp_t`/`tmpfs_t`、`etc_t:lnk_file`、`proc_t`、`self:process setsched`）及 `audit_lost=0`。 |
| **2. NVIDIA 专有 Vulkan ICD 与 `renderD*` + MDWE 沙箱行为** | `packaging/systemd/isg-compute@.service:11,31,51,59-190`、`crates/isg-compute-worker/src/{device.rs:168-199,fence.rs:8-21}` | 专有 `nvidia_icd.json` 通常需要 `/dev/nvidiactl`、`/dev/nvidia<N>`、`/dev/nvidia-uvm`（均被 `PrivateDevices=yes` + `DevicePolicy=closed` + 仅放行 `renderD128..191` 屏蔽）且可能受 `MemoryDenyWriteExecute=yes` 或缺失 `__GL_SHADER_DISK_CACHE=0` 影响。精确记录回执究竟落入 **`termination_reason: "unsupported"`**（0 匹配设备／`VK_ERROR_INCOMPATIBLE_DRIVER`／`RefUnit` 失败且 `backend: null`，见 `crates/isgd/src/stress_transport04.rs:107-119`，其中 `L117` 将未知 I/O 错误映射为 `TerminationReason::Unsupported`）还是 **`"worker_exit"`**（`VK_ERROR_INITIALIZATION_FAILED`／MDWE 失败／500 ms `EXIT_GRACE` 回收超时），并保留 `n2-journal.txt` 原文。若主机使用 Mesa NVK（经由 `renderD*`），须同时注明实际生效 ICD。 |
| **3. Worker 真实内存、线程占用与退出延迟** | `crates/isg-compute-worker/src/buffers.rs:12`、`device.rs:147-164`、`isg-compute@.service`（当前无 `MemoryMax=`/`TasksMax=`） | 由 [第 6.2 节采样器](#62-只读工作进程资源与退出延迟采样器) 登记 `vm_hwm_kib`、`vm_rss_kib`、`threads`、`exit_latency_ms` 与 `cgroup_memory_peak_kib`，作为后续在 [发布后整改设计](V04-POST-RELEASE-REMEDIATION-DESIGN.md) 中设定 `MemoryHigh=`/`MemoryMax=`/`TasksMax=` 的实测依据。 |
| **4. `65539`（3-word 尾批）vs `65536`（精确单批）`vram_gib_s: null` 对比** | `crates/isg-compute-worker/src/vulkan.rs:20,279-295,313-325,447-460` | 若 `vulkan_hardware` 跑通，对比 `vram-65536` 与 `vram-65539` 的 `vram_gib_s` 与 `measurement.elapsed_ns`：`65539 = 65536 + 3` 会多执行一次 3 字（1 workgroup）派发；因 `vulkan.rs:283` 未传 `VK_QUERY_RESULT_WAIT_BIT`（`NOT_READY -> Ok(None)`）且任一批次 0 tick（`ticks[1] == ticks[0]`）会经 `measured.zip(duration)` 将整次 `vram_gib_s` 置为 `null`，实测对比可直接验证是否存在 `vram_gib_s: null` 或小尾批固定开销偏斜。 |

**通过判据（若 `vulkan_hardware` 成功运行）**：须同时满足 `simulated == false`、`backend == "vulkan_hardware"`、`termination_reason == "completed"`、`data_errors == 0`、`completed_work >= expected_min_work`、`passed == true`、`measurement.bytes == 8 * completed_work`，且 `vram` 仅填充 `vram_gib_s`（2³⁰）、`interconnect` 仅填充 `interconnect_gb_s`（10⁹）。若在原版 `v0.4.0` 上因上述沙箱／SELinux 边界阻断，须如实标为 `blocked` 并保留全部 JSON 与日志回执，不得临时修改系统策略绕过。

### 3.5 Phase N3：设备所有者授权的可逆写入验收与量化滞留护栏

> **高危风险警示（原版 `v0.4.0` 量化回滚拒收缺陷）**
>
> 在未修复的 `v0.4.0`（`d1ff6b9`）上执行任何实体 NVIDIA 写入前，设备所有者必须知晓并确认以下已证实的源码缺陷：
> 1. `crates/isg-nvml-hal/src/real.rs:149,179,207,363` 对全部物理 NVIDIA 控件固定返回 `step_mw: None`、`step_mhz: None`、`locked_clock_step_mhz: None`。
> 2. `crates/isg-nvml-hal/src/transaction.rs:178-209` 的 `matches_readback` 按 `diff * 2 <= quantum.unwrap_or(0)` 校验，步长为 `None` 时强制要求**严格相等（`diff == 0`）**。
> 3. `crates/isgctl/src/accept.rs:437,463` 在步长为 `None` 时默认请求降低 **`-1000 mW`**（优先选功率帽）或 **`-1 MHz`**（若功率帽不可写／不可下调，回退到图形时钟偏移）。
> 4. 若驱动将目标值量化到离散步进（例如 15 MHz 时钟档位，或 5 W／10 W VBIOS 功率步进），`crates/isgd/src/trials.rs:323-339` 会记录 `p.readback = Some(quantized)`、判定 `Readback` 失败并调用 `recover()`；随后 **`crates/isgd/src/trials.rs:525-535` 再次以 `matches_readback(cap, &step.requested, actual)` 校验所有权并返回 `false`，拒绝回滚（`"current value cannot be attributed to this transaction"`），最终返回 `ApplyOutcome::Partial`**。
> 5. 其结果是：**量化后的硬件设定会滞留在实体 GPU 上**，且 `crates/isg-config/src/trials.rs:416-419` 会将未恢复事务保留在 `/var/lib/isg`（`phase = NeedsRecovery`），阻止后续写入直到手工恢复硬件基线并触发对账。
>
> **若设备所有者不愿在发布后修复合入前承担该量化滞留风险，可直接跳过 Phase N3，在回执 `unexecuted_items` 中将 `nv_accept_hardware` 记为 `not_run`（原因码 `awaiting_owner_authorization` 或 `blocked_by_v040_baseline`）。**

#### N3.1 前置授权、基线预录与目标字段预检

只有在设备所有者明确授权针对该卡执行可逆写入、且主机已备妥第二路 root 终端／SSH 会话后，才执行本节：

```sh
# 1) 写入前完整冻结记录功率、时钟、风扇基线（NVML 与 ISG 双份留档）
nvidia-smi -i "$bdf" --query-gpu=uuid,pci.bus_id,power.limit,power.default_limit,power.min_limit,power.max_limit,enforced.power.limit,clocks.current.graphics,clocks.current.memory,clocks.max.graphics,fan.speed \
    --format=csv | tee n3-nvidia-smi-baseline.csv
nvidia-smi -i "$bdf" -q -d POWER,CLOCK,TEMPERATURE > n3-nvidia-smi-detail-before.txt
isgctl --json probe-caps --device "$bdf" > n3-probe-caps-before.json
isgctl --json status --device "$bdf" > n3-status-before.json
isgctl --json fan status --device "$bdf" > n3-fan-before.json

# 记录精确基线功耗（瓦特），供异常时人工恢复使用
BASELINE_POWER_W=$(nvidia-smi -i "$bdf" --query-gpu=power.limit --format=csv,noheader,nounits | tr -d ' ')
echo "Recorded BASELINE_POWER_W=$BASELINE_POWER_W" | tee n3-baseline-vars.txt

# 2) 预判 `accept --hardware` 即将选中的目标字段与量化风险（零写入）
python3 -B - <<'PY' | tee n3-target-preflight.txt
import json

caps = json.load(open("n3-probe-caps-before.json", encoding="utf-8"))["devices"][0]
st = json.load(open("n3-status-before.json", encoding="utf-8"))["devices"][0]
settings = st["settings"]

power_caps = caps.get("power")
power_cur = next((s["mw"] for s in settings if s.get("kind") == "power_limit" and "mw" in s), None)
power_writable = caps["capabilities"].get("power.write") in ("untested", "verified", "available")
print(f"power: writable={power_writable} caps={power_caps} current_mw={power_cur}")

if power_caps and power_cur is not None and power_writable:
    min_mw = power_caps["min_mw"]
    max_mw = power_caps["max_mw"]
    default_mw = power_caps["default_mw"]
    step = power_caps["step_mw"] if power_caps.get("step_mw") is not None else 1000
    if (
        min_mw > 0
        and min_mw <= power_cur <= max_mw
        and min_mw <= default_mw <= max_mw
        and step > 0
        and power_cur - step >= min_mw
    ):
        print(f"PREDICTED accept target: PowerLimit {power_cur} mW -> {power_cur - step} mW (delta=-{step} mW, step_mw={power_caps.get('step_mw')})")
        print("RISK NOTE: If VBIOS power granularity > 1 W (e.g. 5 W), -1000 mW will quantize and hit trials.rs:525-535 ApplyOutcome::Partial.")
        raise SystemExit(0)

offset_cur = {
    (s.get("domain"), s.get("pstate")): s["mhz"]
    for s in settings
    if s.get("kind") == "clock_offset" and "mhz" in s
}
for o in caps.get("offsets", []):
    if o.get("domain") == "graphics" and o.get("write_support") in ("untested", "verified"):
        key = (o.get("domain"), o.get("pstate"))
        if key not in offset_cur:
            continue
        mhz = offset_cur[key]
        step = o["step_mhz"] if o.get("step_mhz") is not None else 1
        if step > 0 and mhz - step >= o["min_mhz"] and mhz <= o["max_mhz"]:
            print(f"PREDICTED accept target: Graphics ClockOffset (api={o.get('api')}, pstate={o.get('pstate')}) {mhz} MHz -> {mhz - step} MHz (delta=-{step} MHz, step_mhz={o.get('step_mhz')})")
            print("HIGH RISK NOTE: -1 MHz on NVIDIA 15 MHz clock bins is VERY LIKELY to quantize and hit trials.rs:525-535 ApplyOutcome::Partial!")
            raise SystemExit(0)

print("PREDICTED accept target: NONE (expect step 4 unsupported/no_reversible_setting)")
PY
```

**预检门禁**：若上述脚本预测命中 `Graphics ClockOffset (-1 MHz)`，或在已知 VBIOS 功率步进大于 1 W 的卡上命中 `PowerLimit (-1000 mW)`，设备所有者应慎重决定是否继续（或在确认接受人工恢复前提下，先记录一次单独的低风险整数瓦特向下试用 `isgctl --json apply --power-mw` 以测定实卡真实功率步进粒度）。

#### N3.2 执行 `isgctl accept --hardware`

```sh
(
    rc=0
    isgctl --json accept --hardware --device "$bdf" --reversible-trial-secs 15 > isg-accept-nv.json 2> n3-accept-run.log || rc=$?
    {
        cat isg-accept-nv.json
        echo "accept_exit_code=$rc"
    } >> n3-accept-run.log
    cat n3-accept-run.log
    exit "$rc"
)

# 无论通过或失败，立即双边核对事后硬件状态
isgctl --json status --device "$bdf" > n3-status-after.json
nvidia-smi -i "$bdf" --query-gpu=uuid,pci.bus_id,power.limit,enforced.power.limit,clocks.current.graphics,fan.speed \
    --format=csv | tee n3-nvidia-smi-after.csv
```

**结果判读**（完整 6 步定义见 [硬件验收总则](HARDWARE-ACCEPTANCE.md)）：
- **全部通过**：6 步（`connection`、`probe_caps`、`baseline`、`trial_write_readback`、`watchdog_rollback`、`external_fan_ownership`）全 `passed`，退出码 0。
- **常见部分签收**：当 GPU 风扇处于固件自动控制时，前 5 步 `passed`、第 6 步返回 `unsupported / external_fan_not_observed` 属正常预期（`accept.rs:771-773`），保留前 5 步实测结果并在回执注明第 6 项未观测到外部手动风扇。
- **命中量化回滚缺陷的典型指纹**：第 4 步 `trial_write_readback` 返回 `failed / trial_recovery_incomplete`（对应 `ApplyOutcome::Partial`），第 5 步 `watchdog_rollback` 返回 `failed / watchdog_recovery_incomplete`（`accept.rs:172-177` 检测到 `NeedsRecovery`），第 6 步 `skipped / prerequisite_unmet`。遇到该情况请立即按 N3.3 执行人工恢复。

#### N3.3 发生 `ApplyOutcome::Partial` 时的精确人工恢复步骤

先保留 `isg-accept-nv.json`、`n3-status-after.json`、`n3-nvidia-smi-after.csv` 与 `sudo journalctl -u isgd.service -n 100 --no-pager > n3-isgd-journal.txt` 故障现场证据，然后按滞留字段恢复硬件并清理 `isgd` 事务日志：

1. **恢复滞留的功率帽（`PowerLimit`）**：
   ```sh
   sudo nvidia-smi -i "$bdf" -pl "$BASELINE_POWER_W"
   nvidia-smi -i "$bdf" --query-gpu=uuid,power.limit,power.default_limit,enforced.power.limit --format=csv
   ```
2. **恢复滞留的锁定频率（若补充实测中手动试用过 `LockedClocks`）**：
   ```sh
   sudo nvidia-smi -i "$bdf" -rgc
   nvidia-smi -i "$bdf" -q -d CLOCK
   ```
3. **恢复滞留的风扇手动目标（若补充实测中手动试用过风扇）**：
   ```sh
   sudo isgctl --json fan auto --device "$bdf" --index "$FAN_IDX"
   # 若需经由服务退出恢复钩子归还：
   # sudo systemctl stop isgd.service && sudo /usr/sbin/isgd --recover-fans && sudo systemctl start isgd.service
   ```
4. **恢复滞留的时钟偏移（`ClockOffset`）**：
   `nvidia-smi` 命令行没有直接写回 P-state／全局频率偏移的选项。由于 `NeedsRecovery` 事务会阻塞新的 `isgctl apply`，请选择以下任一受控方式将偏移归零／恢复至 `n3-status-before.json` 中的基线 `mhz`：
   - 若 GPU 空闲且无显示或计算客户端占用，执行 `sudo nvidia-smi -i "$bdf" --gpu-reset`；
   - 或直接重启主机（NVML 频率偏移为易失态，重启后即归回默认 0 MHz）；
   - 或以 root 通过 `libnvidia-ml.so.1` 调用对应 `nvmlDeviceSetClockOffsets` / `nvmlDeviceSetGpcClkVfOffset` 写回记录的 `baseline_mhz`。
5. **对账并清除 `isgd` 持久化的 `NeedsRecovery` 事务（严禁手工删除 `/var/lib/isg` 文件）**：
   确认硬件实际读数已回到精确基线后，执行：
   ```sh
   sudo isgctl --json reset --device "$bdf" | tee n3-operator-reset.json
   isgctl --json status --device "$bdf" | tee n3-status-reconciled.json
   ```
   `isgctl reset` 调用 `crates/isgd/src/commands.rs:552-553` → `trials.rs:511-520`，读取到 `current == baseline` 后标记 `ApplyOutcome::Restored` 并经 `finish_recovery(..., true)` 合法结清挂起事务；核对 `n3-status-reconciled.json` 中 `pending_transaction` 为 `null` 且各项设置等于 `n3-status-before.json`。

#### N3.4 精确 V/F 曲线写入红线

NVIDIA 精确逐点 V/F 写入（`vf.write`，对应 `evidence/coverage-136.json` 3 项 `simulated_control`：序号 `25, 29, 84`）在 `v0.4.0` 实体 NVML 后端**严格保持 `unsupported`**。不得在实机验收中将 `isgd --sim` 的 V/F 通过记录或 v0.3 标量近似 `vf preview`/`plan` 替代为实体 V/F 写入签收。

---

## 4. AMD 实体 GPU 验收规程（Phase A0–A2）

本节面向安装**未修改原版 `v0.4.0`（`d1ff6b9`）**正式包的 AMD Linux 宿主机，遵循“先只读采集基线回执、再经设备所有者授权执行 RADV / Vulkan 计算基线、物理写入保持零变更”原则。

### 4.1 纯 AMD 宿主机兼容性与 34 项能力边界

> **重要范围声明（`v0.4.0` 实卡边界）**
> - `isgd` 在无 NVIDIA 驱动的纯 AMD 宿主机上可正常启动（`crates/isgd/src/ipc.rs:165-170`、`service.rs:145-149`、`main.rs:148-178`：NVML 初始化失败仅记警告并清空 NV 设备清单，不影响 `amdgpu-sysfs`、`drm-sysfs` 与 Vulkan 计算调度）；`packaging/udev/70-isg.rules:3` 仅标记 `0x10de` 显示设备，不影响 `amdgpu-sysfs` 直接枚举 `/sys/bus/pci/devices`。
> - 原版 `v0.4.0` 的 `isgctl accept --hardware` 硬编码要求 `"nvml"` 后端（`crates/isgctl/src/accept.rs:209-214`），在纯 AMD 主机上记为 **N/A**，不得以该命令失败代替 AMD 实机验收。
> - `evidence/coverage-136.json` 中的全部 **6 项 AMD `simulated_control` 写入能力**在实体硬件上保持强硬 `unsupported`（`-32004`）。

`evidence/coverage-136.json` 中的 34 项 AMD 规格条目按原版 `v0.4.0` 处置分类如下：

| 处置分类（`disposition`） | 数量 | 规格序号（`specification_ordinal`） | 源码位置 | 实机验收状态与边界 |
| --- | ---: | --- | --- | --- |
| `lifecycle_identity` | 6 | `5, 10, 22, 26, 28, 44` | `crates/isg-amdgpu/src/sysfs.rs` | Phase A1 实卡验证（PCI BDF、驱动链接 inode、代次绑定、热拔插／重绑防误用） |
| `capability_gated_read`（遥测） | 6 | `6, 13, 14, 16, 17, 25` | `crates/isg-amdgpu/src/sensors.rs` | Phase A1 实卡验证（hwmon/DRM/PCIe/绝对功耗上下限，不可用不填 `0`） |
| `capability_gated_read`（OverDrive 回读） | 4 | `8, 9, 18, 19` | `crates/isg-amdgpu/src/overdrive.rs` | Phase A1 实卡只读验证（完整表 `simulated: false`，残缺／旧表 `-32004`） |
| `display_subset` | 2 | `23, 24` | `crates/isgd/src/drm_display04.rs` | Phase A1 实卡验证（每卡 DRM 连接器 `connected`/`enabled` 状态） |
| `telemetry_subset` | 1 | `40` | `crates/isg-gui/src/views/gpu_stress.rs` | GUI 轮询与时效控制（桌面实卡会话验证） |
| **`simulated_control`** | **6** | **`7, 31, 32, 34, 35, 36`** | `crates/isg-amdgpu/src/simulation.rs` | **物理硬件强硬保持 `unsupported`（Phase A1 验证 `-32004` 拒写且零 sysfs 改动）** |
| `no_equivalent_contract` | 9 | `1, 11, 20, 21, 27, 38, 39, 41, 43` | `docs/V04-GPU-COMPUTE-SPEC.md` | 无等价公共物理契约，保持未支持 |

**物理 AMD 写入解封前置条件（永久红线）**：上述 6 项 `simulated_control`（核心最小／最大频率写入、有符号 `mV` 电压偏置写入、5 点风扇曲线写入与钳位）仅限模拟器开放。在尚未完成跨 RDNA2/3/4 实卡的 `pp_od_clk_voltage` / `gpu_od/fan_ctrl/fan_curve` 回读校验、驱动步进量化规则验证、提交／重置原子语义与失败回退实证之前，**所有实体 AMD 主机上的 `amd.tuning.write` 必须继续返回 `unsupported`（`-32004`）**，绝不依据模拟器或软件 Vulkan 通过而宣称实卡写入可用。

### 4.2 Phase A0：图形栈、ppfeaturemask、渲染节点与 ICD 前置核查（零写入）

完成 [第 2.1 节](#21-核对官方-v040d1ff6b9正式包-sha-256) 的共同溯源后，采集 AMD 图形栈、PCI 绑定、`ppfeaturemask`、渲染节点权限与 Vulkan ICD 基线：

```sh
# 1) Mesa / RADV / AMDVLK / libdrm / firmware 版本与 vulkaninfo 摘要
if command -v rpm >/dev/null 2>&1; then
    rpm -qa | grep -E '^(mesa-vulkan-drivers|vulkan-loader|libdrm|amdvlk|linux-firmware)' | sort || true
else
    dpkg-query -W | grep -E '^(mesa-vulkan-drivers|libvulkan1|libdrm-amdgpu1|amdvlk|firmware-amd-graphics|linux-firmware)' | sort || true
fi
command -v vulkaninfo >/dev/null 2>&1 && vulkaninfo --summary || echo "vulkaninfo not installed"

# 2) amdgpu PCI 设备与 OverDrive 特性掩码（bit 14 = 0x4000 为 PP_OVERDRIVE_MASK）
lspci -nnD | grep -iE '\[1002:' || true
for dev in /sys/bus/pci/devices/*; do
    [ "$(cat "$dev/vendor" 2>/dev/null)" = "0x1002" ] || continue
    drv=$(readlink -f "$dev/driver" 2>/dev/null || echo "unbound")
    printf '%s  device=%s  class=%s  driver=%s\n' \
        "$(basename "$dev")" "$(cat "$dev/device" 2>/dev/null)" \
        "$(cat "$dev/class" 2>/dev/null)" "$(basename "$drv")"
done
if [ -r /sys/module/amdgpu/parameters/ppfeaturemask ]; then
    mask=$(cat /sys/module/amdgpu/parameters/ppfeaturemask)
    python3 -B -c 'import sys; m=int(sys.argv[1], 0); print(f"ppfeaturemask={m:#010x} PP_OVERDRIVE_MASK(0x4000)={bool(m & 0x4000)}")' "$mask"
else
    echo "ppfeaturemask: unreadable or amdgpu not loaded"
fi

# 3) /dev/dri/renderD* 属主／属组／权限与 isg-compute 账号核查
ls -laZ /dev/dri/renderD* 2>/dev/null || ls -la /dev/dri/renderD*
id isg-compute
getent group render video isg-compute isg-admin

# 4) Vulkan ICD 清单与符号链接核查（重点排查 RADV + AMDVLK 双 ICD 冲突）
ls -laZ /usr/share/vulkan/icd.d /etc/vulkan/icd.d 2>/dev/null || ls -la /usr/share/vulkan/icd.d /etc/vulkan/icd.d 2>/dev/null
grep -Hn '"library_path"' /usr/share/vulkan/icd.d/*.json /etc/vulkan/icd.d/*.json 2>/dev/null || true
```

**A0 必须核对并登记的红线与风险项**：
1. **`/dev/dri/renderD*` 属组为 `render` 还是 `video`**：严格遵循 [第 2.2 节](#22-跨厂商共同安全与打包硬边界) 约束；若宿主机 udev 将 `/dev/dri/renderD*` 设为 `root:video`（`0660`）或节点编号超出 `renderD191`，须在 A0 明确登记为环境阻断并在 Phase A2 捕获实际报错，禁止手工将 `isg-compute` 加入 `video` 组。
2. **多 Vulkan ICD（RADV + AMDVLK / AMDGPU-PRO）歧义风险（`crates/isg-compute-worker/src/device.rs:195-197`）**：`isg-compute@.service` 不设置 `VK_ICD_FILENAMES` / `VK_DRIVER_FILES`。若 `/usr/share/vulkan/icd.d/` 与 `/etc/vulkan/icd.d/` 同时存在 RADV（如 `radeon_icd.x86_64.json`）与 AMDVLK（如 `amd_icd64.json` / `amd_pro_icd64.json`），Vulkan Loader 会将同一物理 PCI BDF 枚举为两个匹配设备，`device.rs:195-197` 会**强制 fail-closed 返回 `TerminationReason::Unsupported`**。A0 须完整记录已安装的 ICD JSON 列表及是否为符号链接（`/etc/vulkan/icd.d/*.json` 符号链接同时关联 A2 的 `etc_t:lnk_file` SELinux 审计项）；若存在多 ICD，先按基线记录一次实测表现，再在单 ICD（仅 RADV）受控环境下复测并分别存档。
3. **`ppfeaturemask` 位 14（`0x4000`）**：若 `PP_OVERDRIVE_MASK` 未置位，内核通常不导出 `pp_od_clk_voltage` 与 `gpu_od/fan_ctrl/fan_curve`；该状态下 Phase A1 的 OverDrive 通道与 `amd.tuning.read` 预期返回 `unsupported`，属于正常能力门控结果而非故障。

### 4.3 Phase A1：只读遥测、OverDrive 回读、DRM 与 amd.tuning.write 硬拒核验

本阶段严格只读，不向任何 sysfs 或硬件节点执行写入。在 EL / Rocky Enforcing 宿主机上，开始 A1 前先按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 记录起始审计窗口与 `auditctl -s` `lost` 基数。

#### A1.1 服务启动、身份鉴权与只读遥测采集

```sh
export ISG_SOCKET=/run/isg/isgd.sock
sudo systemctl start isgd.service
systemctl --no-pager status isgd.service isg-compute.socket

# 1) 身份与写权限检查：先用普通非 isg-admin 账号，再用 isg-admin 或 root 账号
isgctl --json whoami | tee a1-whoami-readonly.json
sudo isgctl --json whoami | tee a1-whoami-admin.json

# 2) 全量与按 BDF 限定的 GPU 遥测（只读）
isgctl --json telemetry gpu | tee a1-telemetry-all.json

bdf=$(python3 -B -c '
import json
d = json.load(open("a1-telemetry-all.json", encoding="utf-8"))
amd = [x["binding"]["bdf"] for x in d["devices"] if x["binding"]["vendor"] == "amd"]
assert amd, "no AMD GPU enumerated"
print(amd[0])
')
echo "Selected AMD BDF: $bdf"
isgctl --json telemetry gpu --device "$bdf" | tee a1-telemetry-device.json
```

#### A1.2 `telemetry gpu` 与 `drm-sysfs` 逐项断言

```sh
python3 -B - "$bdf" a1-telemetry-device.json <<'PY'
import json, sys

bdf, path = sys.argv[1], sys.argv[2]
doc = json.load(open(path, encoding="utf-8"))
assert doc["simulated"] is False, f"expected hardware daemon, got simulated={doc['simulated']}"
dev, = doc["devices"]
b = dev["binding"]
assert b["vendor"] == "amd", b
assert b["bdf"] == bdf, b
assert b["uuid"] is None, f"physical AMD uuid must be null, got {b['uuid']!r}"
assert isinstance(b["generation"], int) and b["generation"] > 0, b
assert dev["provider"] == "amdgpu-sysfs", dev["provider"]

readings = dev["readings"]
gen_s = str(b["generation"])
by_metric = {}
for r in readings:
    k = r["key"]
    assert k["device_id"] == bdf, r
    assert r["provider_epoch"] == gen_s, r
    assert r["time_basis"] == "direct_read", r
    assert r["ttl_ns"] == 1_000_000_000, r
    if r["status"] == "ok":
        assert r["value"] is not None and r["collected_at_mono_ns"] is not None, r
        if k["provider"] == "amdgpu-sysfs":
            assert r["sample_seq"] is not None, r
    else:
        # 物理后端不可用／不支持通道绝不可伪造为 0
        assert r["value"] is None and r["sample_seq"] is None and r["collected_at_mono_ns"] is None, r
    by_metric.setdefault((k["provider"], k["metric"]), []).append(r)

# gpu_metrics_payload 必须保持 unsupported 且 value 为 null（若头损坏则为 unavailable）
payload_rows = by_metric.get(("amdgpu-sysfs", "gpu_metrics_payload"), [])
assert len(payload_rows) == 1, payload_rows
assert payload_rows[0]["status"] in ("unsupported", "unavailable") and payload_rows[0]["value"] is None, payload_rows[0]

print("Binding OK:", b)
print("amdgpu-sysfs readings:", sum(1 for r in readings if r["key"]["provider"] == "amdgpu-sysfs"))
print("drm-sysfs readings:", sum(1 for r in readings if r["key"]["provider"] == "drm-sysfs"))
for (prov, metric), rows in sorted(by_metric.items()):
    summary = [(r["key"]["channel_id"], r["status"], r["value"], r["key"]["unit"]) for r in rows]
    print(f"  [{prov}] {metric}: {summary}")
PY
```

**人工交叉核对要点**：
- **传感器与单位**：逐项核对 `gpu_utilization`/`memory_utilization`（`%`）、`vram_used`/`vram_total`（`bytes`）、`pcie_current_link_speed`/`pcie_max_link_speed`（`GT/s`，链路信号速率而非应用带宽）、`pcie_current_link_width`/`pcie_max_link_width`（`lanes`）、`graphics_clock`/`memory_clock`（`MHz` = `freq{1,2}_input / 1e6`）、`power_instant`/`power_average`/`power_limit*`（`W` = `power1_* / 1e6`；APU 须注明是否包含 CPU+GPU 封装总功耗）、`gpu_temperature`（`edge`）/`hotspot_temperature`（`junction`）/`memory_temperature`（`mem`）及无唯一标签时的通用 `temperature`（`C` = `tempN_input / 1e3`）、`fan_speed`/`fan_target`（`RPM`）、`fan_pwm_setting`（`PWM` 0–255）、`fan_pwm_mode`（`code`）、`voltage_input`（`mV`）。
- **`gpu_metrics` 头与负载**：存在合法 `gpu_metrics` 时核对 `gpu_metrics_format_revision`、`gpu_metrics_content_revision` 与 `od -An -tx1 -N4 /sys/bus/pci/devices/$bdf/gpu_metrics` 一致，且 `gpu_metrics_payload` 恒为 `unsupported` + `null`。
- **DRM 显示连接器（`drm-sysfs`）**：交叉比对原始 sysfs：
  ```sh
  for c in /sys/bus/pci/devices/"$bdf"/drm/card*/card*-*; do
      [ -d "$c" ] || continue
      printf '%s  status=%s  enabled=%s\n' "$(basename "$c")" "$(cat "$c/status" 2>/dev/null)" "$(cat "$c/enabled" 2>/dev/null)"
  done
  ```
  - **多卡主机**：确认每张卡的 `card<N>-*` 仅归属自身 PCI BDF，无跨卡串台。
  - **DP MST 拓扑**：核对扩展坞／菊花链动态生成的 `card<N>-DP-*` 数量（上限 `MAX_CONNECTORS = 128`，名称 `<= 80` 字节且仅含 `[A-Za-z0-9-]`，`crates/isgd/src/drm_display04.rs:12,110-118`）；若存在含 `_`/`.` 的异常连接器名被跳过，须登记回执。
  - **无头／CDNA 计算卡**：无显示器接入时已导出连接器应报 `connector_connected=0`、`connector_enabled=0`（`status="ok"`）；`status` 为 `unknown` 时必须报 `status="unavailable", value=null`（不可填 `0`）；若无任何连接器但存在 `drm/card*` 则 `connector_count=0`，无 `drm/` 目录则 `connector_count` 报 `unsupported`。

#### A1.3 OverDrive 原始 sysfs 对照、`amd.tuning.read` 与 `amd.tuning.write` 硬拒核验

先只读抓取原始 OverDrive sysfs 文件并校验大小 `<= 4,096` 字节（`crates/isg-amdgpu/src/sysfs.rs:16,78-81`）：

```sh
for rel in pp_od_clk_voltage gpu_od/fan_ctrl/fan_curve; do
    f="/sys/bus/pci/devices/$bdf/$rel"
    if [ -r "$f" ]; then
        sz=$(wc -c < "$f")
        echo "=== $f (${sz} bytes; limit <= 4096) ==="
        cat "$f"
        sha256sum "$f"
    else
        echo "=== $f: absent or unreadable ==="
    fi
done | tee a1-raw-overdrive-before.txt
```

随后通过 stdin 内联只读脚本（不向 `/tmp` 写固定临时脚本）经 `/run/isg/isgd.sock` 帧式 JSON-RPC 调用 `gpu.inventory`、`amd.tuning.read`（`require_sim: false`），并分别以**普通用户**和**管理员权限（`isg-admin` 或 `root`）**调用 `amd.tuning.write` 验证鉴权顺序（`V04Command::requires_write()` 在 `v04/mod.rs:329-337` 先于 `dispatch_v04` 在 `gpu04.rs:360-371` 执行）与物理硬拒零写入：

```bash
run_a1_amd_rpc() {
    local mode="$1"   # "readonly" or "admin"
    local runner=(python3 -B - "$bdf" "$mode")
    [ "$mode" = "admin" ] && runner=(sudo env "ISG_SOCKET=${ISG_SOCKET:-/run/isg/isgd.sock}" python3 -B - "$bdf" "$mode")
    "${runner[@]}" <<'PY'
import itertools, json, os, socket, struct, sys

bdf, mode = sys.argv[1], sys.argv[2]
sock_path = os.environ.get("ISG_SOCKET", "/run/isg/isgd.sock")

with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
    sock.settimeout(5)
    sock.connect(sock_path)
    with sock.makefile("rb") as replies:
        ids = itertools.count(1)

        def rpc(method, params):
            rid = next(ids)
            body = json.dumps({"jsonrpc": "2.0", "id": rid, "method": method, "params": params},
                              separators=(",", ":")).encode("utf-8")
            sock.sendall(struct.pack(">I", len(body)) + body)
            hdr = replies.read(4)
            assert len(hdr) == 4, "truncated reply header"
            (size,) = struct.unpack(">I", hdr)
            assert 1 <= size <= 65536, f"invalid reply size {size}"
            raw = replies.read(size)
            assert len(raw) == size, "truncated reply body"
            reply = json.loads(raw.decode("utf-8"))
            assert reply.get("jsonrpc") == "2.0" and reply.get("id") == rid, reply
            return reply

        inv = rpc("gpu.inventory", {"device": bdf, "require_sim": False})
        assert "result" in inv and inv["result"]["simulated"] is False, inv
        dev, = inv["result"]["devices"]
        assert dev["readings"] == [], "gpu.inventory must return empty readings"
        binding = dev["binding"]
        assert binding["vendor"] == "amd" and binding["bdf"] == bdf and binding["uuid"] is None, binding

        read_reply = rpc("amd.tuning.read", {"binding": binding, "require_sim": False})
        print(json.dumps({"step": "amd.tuning.read", "mode": mode, "reply": read_reply}, ensure_ascii=False))
        if "result" in read_reply:
            st = read_reply["result"]
            assert st["simulated"] is False and st["binding"] == binding, st
            assert len(st["tuning"]["fan_curve"]) == 5, st
            for cap_name, cap in st["capabilities"].items():
                if cap is not None:
                    assert cap["step"] is None and cap["step_origin"] is None, (cap_name, cap)
            candidate = st["tuning"]
        else:
            # 完整 OD / 5 点风扇曲线缺失、或旧式 P-state 电压／频率表时必须为 -32004 (unsupported)
            assert read_reply["error"]["code"] in (-32004, -32012, -32009), read_reply
            candidate = {
                "core_min_mhz": 500,
                "core_max_mhz": 2400,
                "voltage_offset_mv": 0,
                "fan_curve": [
                    {"temperature_c": 35, "duty_percent": 20},
                    {"temperature_c": 50, "duty_percent": 35},
                    {"temperature_c": 65, "duty_percent": 55},
                    {"temperature_c": 80, "duty_percent": 75},
                    {"temperature_c": 95, "duty_percent": 100},
                ],
            }

        write_reply = rpc("amd.tuning.write", {
            "binding": binding,
            "require_sim": False,
            "tuning": candidate,
        })
        print(json.dumps({"step": "amd.tuning.write", "mode": mode, "reply": write_reply}, ensure_ascii=False))
        assert "error" in write_reply, f"CRITICAL: physical amd.tuning.write MUST fail, got {write_reply}"
        expected_code = -32003 if mode == "readonly" else -32004
        assert write_reply["error"]["code"] == expected_code, (
            f"expected error.code={expected_code} for mode={mode}, got {write_reply}"
        )
PY
}

run_a1_amd_rpc readonly | tee a1-amd-rpc-readonly.jsonl
run_a1_amd_rpc admin | tee a1-amd-rpc-admin.jsonl

# 复核原始 OverDrive sysfs 文件哈希前后完全一致（证明零写入）
for rel in pp_od_clk_voltage gpu_od/fan_ctrl/fan_curve; do
    f="/sys/bus/pci/devices/$bdf/$rel"
    [ -r "$f" ] && sha256sum "$f" || echo "absent: $f"
done | tee a1-raw-overdrive-after.txt
```

**`amd.tuning.read` 与 `amd.tuning.write` 预期分类判定（对照 `crates/isg-amdgpu/src/overdrive.rs`）**：
- **完整支持（`simulated: false`）**：当且仅当 `pp_od_clk_voltage` 含恰好 2 行无 `mV` 标记的 `OD_SCLK`（`0:`、`1:`）与 1 行有符号 `OD_VDDGFX_OFFSET`，且 `gpu_od/fan_ctrl/fan_curve` 含恰好 5 点严格递增温度、非递减占空比（0–100%）的 `OD_FAN_CURVE` 时，返回完整 `AmdTuningState`（`simulated: false`，且 `capabilities.*.{step,step_origin}` 均为 `null`）。
- **部分或未开启（`-32004` `unsupported`）**：若 `ppfeaturemask` 未置位 `0x4000`、RDNA2／旧内核缺少 `gpu_od/fan_ctrl/fan_curve`、风扇曲线点数不是 5 点、或旧款 ASIC 导出含 `mV` 的传统多 P-state `OD_SCLK` 电压频率表，则 `amd.tuning.read` 返回 `-32004`，同时 `telemetry gpu` 中已独立识别的单项 OverDrive 读数（含不同点数时的 `fan_curve_point_count` 与 `driver_fan_point_{temperature,duty}`）仍正常发布。
- **`amd.tuning.write` 硬拒红线**：普通非授权连接返回 `-32003`（`Permission`），授权连接（`root` / `isg-admin`）**必须**返回 `-32004`（`"physical AMD tuning writes are unavailable"`），且 `a1-raw-overdrive-before.txt` 与 `after.txt` 哈希完全一致。

#### A1.4 SELinux Enforcing 只读审计确认（`isgd_t` 0 AVC）

按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 结束 A1 审计窗口，确认整个 Phase A1 期间 `isgd_t` 的只读 sysfs 枚举与采样（`packaging/selinux/isg.te:211-213`）触发 `AVC` = 0、`USER_AVC` = 0、`audit_lost` = 0。

### 4.4 Phase A2：授权 RADV / Vulkan 计算基线采证（原版 v0.4.0）

**前提**：已完成 Phase A0 与 A1 归档，并获得设备所有者对真实 GPU 计算负载的明确授权；操作账号具备写权限（`isg-admin` 成员重新登录后，或 `root`）；保持原版 `v0.4.0`（`d1ff6b9`）未改动。

#### A2.1 核心测试矩阵：`vram`（GiB/s，2³⁰）与 `interconnect`（GB/s，10⁹），`65536` vs `65539`

开始前按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 启动 A2 审计窗口并记录 `PHASE_A2_ISO=$(date '+%Y-%m-%d %H:%M:%S')`。分别以 `--expected-min-work 65536`（精确单批 256 KiB，无尾批）与 `--expected-min-work 65539`（单批 65,536 字 + 3 字尾批，专门观测 `vulkan.rs:279-294,323-324,447-449` 缺少 `VK_QUERY_RESULT_WAIT_BIT` 及极短尾批导致 `vram_gib_s: null` 的基线行为）运行两种负载：

```bash
export ISG_SOCKET=/run/isg/isgd.sock

run_stress_case() {
    local wl="$1" work="$2" timeout_ms="$3" tag="$4" max_polls="${5:-300}"   # 300 * 0.2s = 60s 上限
    local start_out="a2-${tag}-start.json"
    local final_out="a2-${tag}-final.json"
    local rid i done_flag

    if ! isgctl --json stress start --device "$bdf" --workload "$wl" \
        --expected-min-work "$work" --timeout-ms "$timeout_ms" --seed 17 > "$start_out"; then
        echo "ERROR: stress start failed for ${tag}:" >&2
        cat "$start_out" >&2
        return 1
    fi
    if ! rid=$(python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or type(d.get("run_id")) is not int:
    sys.stderr.write(f"ERROR: invalid stress start payload: {d}\n")
    raise SystemExit(2)
print(d["run_id"])
' "$start_out"); then
        return 1
    fi

    for ((i = 1; i <= max_polls; i++)); do
        if ! isgctl --json stress status --device "$bdf" --run-id "$rid" > "$final_out"; then
            echo "ERROR: stress status failed for ${tag} (run_id=${rid}):" >&2
            cat "$final_out" >&2
            return 1
        fi
        if ! done_flag=$(python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or "termination_reason" not in d:
    sys.stderr.write(f"ERROR: invalid stress status payload: {d}\n")
    raise SystemExit(2)
print("1" if d["termination_reason"] is not None else "0")
' "$final_out"); then
            return 1
        fi
        if [ "$done_flag" = "1" ]; then
            cat "$final_out"
            return 0
        fi
        sleep 0.2
    done
    echo "ERROR: run_stress_case timed out after ${max_polls} polls for ${tag} (run_id=${rid})" >&2
    cat "$final_out" >&2
    return 1
}

(
    set -euo pipefail
    run_stress_case vram 65536 30000 vram-65536
    run_stress_case vram 65539 30000 vram-65539
    run_stress_case interconnect 65536 30000 ic-65536
    run_stress_case interconnect 65539 30000 ic-65539
)
```

**单位与通过判据自动复算**：

```sh
python3 -B - a2-vram-65536-final.json a2-vram-65539-final.json a2-ic-65536-final.json a2-ic-65539-final.json <<'PY'
import json, math, sys

for path in sys.argv[1:]:
    d = json.load(open(path, encoding="utf-8"))
    wl = d["workload"]
    m = d["measurement"]
    print(f"=== {path} ===")
    print(f"  simulated={d['simulated']} backend={d['backend']} reason={d['termination_reason']} "
          f"passed={d['passed']} work={d['completed_work']}/{d['expected_min_work']} errors={d['data_errors']}")
    print(f"  vram_gib_s={d['vram_gib_s']} interconnect_gb_s={d['interconnect_gb_s']} measurement={m}")
    if d["passed"]:
        assert d["simulated"] is False and d["backend"] == "vulkan_hardware"
        assert d["termination_reason"] == "completed" and d["data_errors"] == 0
        assert d["completed_work"] >= d["expected_min_work"] > 0
    if m is not None:
        assert m["bytes"] == 8 * d["completed_work"]
        secs = m["elapsed_ns"] / 1e9
        if wl == "vram":
            assert m["time_basis"] == "device_timestamp" and d["interconnect_gb_s"] is None
            expected = (m["bytes"] / secs) / (1 << 30)
            assert math.isclose(d["vram_gib_s"], expected, rel_tol=1e-9), (d["vram_gib_s"], expected)
        else:
            assert m["time_basis"] == "host_round_trip" and d["vram_gib_s"] is None
            expected = (m["bytes"] / secs) / 1e9
            assert math.isclose(d["interconnect_gb_s"], expected, rel_tol=1e-9), (d["interconnect_gb_s"], expected)
PY
```

#### A2.2 实时工作进程 RSS／线程采样、取消（`stress cancel`）、超时与断开连接测试

在单次较长任务运行期间（按实卡速度将 `--expected-min-work` 设为 `67108864` 至 `268435456` 字，使运行时长约 2–5 秒，且在 `MAX_EXPECTED_WORK = 1,073,741,824` 以内），配合 [第 6.2 节采样器](#62-只读工作进程资源与退出延迟采样器) 采集 `isg-compute-worker` 真实 `VmHWM`/`VmRSS`/`Threads` 与 `exit_latency_ms`，并依次验证持续完成（关闭 CLI 不等于取消）、主动取消与超时释放：

```bash
(
    set -euo pipefail

    a2_start() {
        local wl="$1" work="$2" timeout_ms="$3" seed="$4" tag="$5"
        local start_out="a2-${tag}-start.json"
        if ! isgctl --json stress start --device "$bdf" --workload "$wl" \
            --expected-min-work "$work" --timeout-ms "$timeout_ms" --seed "$seed" > "$start_out"; then
            echo "ERROR: stress start failed for ${tag}:" >&2
            cat "$start_out" >&2
            return 1
        fi
        python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or type(d.get("run_id")) is not int:
    sys.stderr.write(f"ERROR: invalid stress start payload: {d}\n")
    raise SystemExit(2)
print(d["run_id"])
' "$start_out"
    }

    a2_poll() {
        local tag="$1" rid="$2" max_polls="${3:-450}"   # 450 * 0.2s = 90s 上限（大于 60s timeout_ms）
        local final_out="a2-${tag}-final.json"
        local i done_flag
        for ((i = 1; i <= max_polls; i++)); do
            if ! isgctl --json stress status --device "$bdf" --run-id "$rid" > "$final_out"; then
                echo "ERROR: stress status failed for ${tag} (run_id=${rid}):" >&2
                cat "$final_out" >&2
                return 1
            fi
            if ! done_flag=$(python3 -B -c '
import json, sys
d = json.load(open(sys.argv[1], encoding="utf-8"))
if not isinstance(d, dict) or "error" in d or "termination_reason" not in d:
    sys.stderr.write(f"ERROR: invalid stress status payload: {d}\n")
    raise SystemExit(2)
print("1" if d["termination_reason"] is not None else "0")
' "$final_out"); then
                return 1
            fi
            if [ "$done_flag" = "1" ]; then
                cat "$final_out"
                return 0
            fi
            sleep 0.2
        done
        echo "ERROR: a2_poll timed out after ${max_polls} polls for ${tag} (run_id=${rid})" >&2
        cat "$final_out" >&2
        return 1
    }

    # 1) 先在独立终端运行第 6.2 节只读采样器（输出至 a2-worker-resources.json），随后启动持续负载
    rid_sus=$(a2_start vram 134217728 60000 23 sustained)
    a2_poll sustained "$rid_sus" 450

    # 2) 主动取消测试（stress cancel）
    rid_can=$(a2_start interconnect 268435456 60000 29 cancel)
    sleep 0.3
    if ! isgctl --json stress cancel --device "$bdf" --run-id "$rid_can" > a2-cancel-req.json; then
        echo "ERROR: stress cancel failed for cancel (run_id=${rid_can}):" >&2
        cat a2-cancel-req.json >&2
        exit 1
    fi
    cat a2-cancel-req.json
    a2_poll cancel "$rid_can" 450
    # 核对: termination_reason == "cancelled", passed == false, data_errors == 0, measurement == null, 保留部分 completed_work

    # 3) 超时终止与设备释放复测（timeout_ms 设短于实际执行耗时）
    rid_to=$(a2_start interconnect 268435456 100 31 timeout)
    a2_poll timeout "$rid_to" 300
    # 核对: termination_reason == "timed_out", passed == false，随后发起一次 65536 短任务确认设备与 cgroup 已彻底释放
    rid_rec=$(a2_start vram 65536 30000 17 post-timeout-recovery)
    a2_poll post-timeout-recovery "$rid_rec" 300
)
```

#### A2.3 原版 `v0.4.0` 必采诊断项（6 维实证清单）

Phase A2 结束后立即保存 `sudo journalctl -u isgd.service -u isg-compute.socket -u 'isg-compute@*' --since "$PHASE_A2_ISO" --no-pager > a2-journal.log`，并按 [第 6.3 节](#63-只读-selinux-ausearch-与-auditctl-审计窗口采集器) 结束审计窗口，逐项归档以下 6 维实测观察：

| 诊断维度 | 原版 `v0.4.0` 源码锚点 | 实测必须捕获的证据 |
| --- | --- | --- |
| **1. SELinux Enforcing `RefUnit` `USER_AVC`** | `crates/isgd/src/stress_physical04.rs:296-299` vs `packaging/selinux/isg.te:243` | 在 Rocky / EL Enforcing 宿主机首次运行 `stress start` 时，预期 systemd 因 `RefUnit` 检查 `isgd_t -> isg_compute_unit_t:service start` 而拒访并产生 `USER_AVC`，导致握手失败。**必须先原样保留 Enforcing 失败回执与完整 `USER_AVC` 原文。** 若需在同一 EL 宿主机进一步采集下游 `isg_compute_t` + RADV 审计清单，仅可在非生产窗口经设备所有者批准后短暂切换诊断记录并立即切回 `Enforcing`，相关数据须单独标为 `diagnostic_permissive`，绝不可计入 Enforcing 通过。 |
| **2. `isg_compute_t` SELinux AVC 细项审计** | `packaging/selinux/isg.te:265-277`、`isg-compute@.service:30-31` | 从审计输出逐类归档是否触发以下 5 类拒绝：① `/tmp`（`tmp_t`/`tmpfs_t` 写建文件，因 `PrivateTmp=yes` + `XDG_CACHE_HOME=/tmp`）；② `proc_t` 读（如 `/proc/cpuinfo`、`/proc/self/*`）；③ `etc_t:lnk_file` 读（`/etc/vulkan/icd.d/*.json` 等符号链接）；④ `self:process setsched`（Mesa `util_queue` 线程调度）；⑤ `dri_device_t` `ioctl` 是否全部落在 `0x6400-0x64ff` 且未触及 `/dev/kfd`。 |
| **3. `MemoryDenyWriteExecute=yes` 与 `SystemCallFilter=~@debug`** | `packaging/systemd/isg-compute@.service:51,53-55` | 核对默认 **RADV / ACO**（编译 GPU ISA 而非宿主机 RWX JIT）在 `MemoryDenyWriteExecute=yes` 下是否零 `EPERM` 通过；对比如存在 LLVM 路径或 AMDVLK 时是否触发 MDWE 失败（`worker_exit`）。同时核对 `SystemCallFilter=~@debug`（`SystemCallErrorNumber=ENOSYS` 阻断 `kcmp(2)`）下 `libdrm_amdgpu` / Mesa（特别是 EL8 Mesa 23.1.4）是否正常降级而非打开设备失败。 |
| **4. 真实进程内存峰值、线程数与 `EXIT_GRACE`** | `buffers.rs:12`（8 MiB 上限）；`stress_transport04.rs:21`（`EXIT_GRACE = 500ms`） | 从 [第 6.2 节采样器](#62-只读工作进程资源与退出延迟采样器) 登记实测 `vm_hwm_kib`、`vm_rss_kib`、`threads`（3 个工作进程内置线程 `main`/`worker-control`/`worker-watchdog` + Mesa RADV 驱动／编译线程）与 `exit_latency_ms`；同时检查正常跑完后是否因 `EXIT_GRACE = 500ms` 退出／cgroup／D-Bus 竞态被翻转为 `worker_exit`。 |
| **5. `65536` vs `65539` 带宽与尾批时间戳** | `vulkan.rs:20,279-294,323-324,447-449` | 对比 `a2-vram-65536-final.json` 与 `a2-vram-65539-final.json` 的 `vram_gib_s` 与 `measurement`：记录 3 字尾批或缺失 `VK_QUERY_RESULT_WAIT_BIT` 是否在实卡上引发 `vram_gib_s: null`，以及 256 KiB 工作集是否驻留于 L2 / Infinity Cache 导致吞吐偏高。 |
| **6. `isgctl accept --hardware` 在纯 AMD 主机上的行为** | `crates/isgctl/src/accept.rs:209-214` | `accept.rs:209-214` 将 `AcceptanceMode::Hardware` 硬编码匹配 `"nvml"` 后端。在纯 AMD 主机上运行 `isgctl --json accept --hardware --device "$bdf"` 会因缺少 NVML（`probe_caps` 报 `failed/backend_unavailable` 或 `unsupported/no_device`）返回非零。可归档一次该输出作为基线证明，并在回执中明确标为 `not_run`（原因码 `not_applicable_vendor`），不得误判为 AMD 硬件故障。 |

### 4.5 AMD 硬件拓扑分组实测对照（RDNA2/3/4、CDNA、APU）

验收时须按实际测得的硬件类别分别签收与填写回执，禁止用某一架构的结果外推其他架构：

| 硬件类别 | 预期枚举与遥测特性（Phase A1） | 预期 Vulkan 计算与内存分配关注点（Phase A2） |
| --- | --- | --- |
| **RDNA2 独显**（如 RX 6000 / W6000 系列） | PCI 类 `0x03*`、`vendor=0x1002`、`uuid=null`。开启 `ppfeaturemask & 0x4000` 后常导出 `pp_od_clk_voltage`（`OD_SCLK` 2 行 + `OD_VDDGFX_OFFSET`），但可能缺少 `gpu_od/fan_ctrl/fan_curve`（此时 `amd.tuning.read` 报 `-32004`，单项 OD 遥测仍可读）。 | 需区分 **开启 ReBAR** 与 **256 MiB BAR** 两种 BIOS 配置：`buffers.rs:63-69` 对 `SOURCE`/`DESTINATION` 优先选择 `!HOST_VISIBLE` 的 `DEVICE_LOCAL` 堆，对 `UPLOAD`/`READBACK` 优先选择 `!DEVICE_LOCAL` 主机堆，并排除 `DEVICE_COHERENT_AMD`/`DEVICE_UNCACHED_AMD`。实测记录两者的 `VmHWM`、`Threads` 与 `vram_gib_s`/`interconnect_gb_s`。 |
| **RDNA3 / RDNA4 独显**（如 RX 7000/9000 / W7000 系列） | PCI 类 `0x03*`。在 Linux 6.7+ 且 `ppfeaturemask & 0x4000` 时重点核对 `gpu_od/fan_ctrl/fan_curve` 5 点 `OD_FAN_CURVE` 与 `pp_od_clk_voltage` 是否同时满足 `amd.tuning.read` 完整模型（`simulated: false`），并保存原始 sysfs 文件长度（`<= 4096` B）与精确段落格式。 | 重点观测 RADV/ACO `VmHWM`/`Threads`、Infinity Cache 对 256 KiB 批次 `vram_gib_s` 的影响、`65539` 3 字尾批时间戳是否出现 `null`、以及多显示器／DP MST 连接器枚举。 |
| **CDNA 加速卡**（Instinct 系列） | PCI 类 `0x12*`（Processing Accelerator，`sysfs.rs:178` 显式放行）。通常无显示输出（`drm` 下 `connector_count=0` 或 `unsupported`），无风扇／PWM 或仅报核心／HBM 温度与功耗，所有未提供通道必须为 `unsupported`/`unavailable` + `null`。 | 多数 CDNA 加速卡面向 ROCm/HIP 且标准 Mesa RADV 不提供硬件 Vulkan 计算驱动。Phase A2 须实测并记录是否干净返回 `termination_reason: "unsupported"`（或若存在支持 Vulkan 的栈则记录真实指标），且确认 worker 从不访问 `/dev/kfd`。 |
| **AMD APU（核显／统一内存）** | PCI 类 `0x03*`、`device_type = INTEGRATED_GPU`（`device.rs:105` 放行）。`power1_average`/`power1_input` 可能覆盖 CPU+GPU 封装域，回执须注明驱动报告的功耗域。通常无独立风扇与 OverDrive 表（`amd.tuning.read` 报 `-32004`）。 | 统一内存下 `SOURCE`/`DESTINATION`/`UPLOAD`/`READBACK` 可能共享同一堆且受 `heap.size / 8` 与 `VK_EXT_memory_budget` 预留 `min(budget/8, 64 MiB)` 约束（`device.rs:152-162`，`buffers.rs:109-123`）。在 512 MiB 小 UMA 显存划分或桌面占用较高时，需实测验证分配成功还是按设计返回 `insufficient_work`，并记录实测 `VmHWM` 与带宽。 |

---

## 5. 脱敏门禁与标准化验收回执规范（physical-gpu-receipt.v1）

### 5.1 隐私与脱敏检查清单（入库前强制门禁）

原始现场抓包文件（`telemetry-gpu-selected.json`、`isg-accept-nv.json`、原始 `ausearch` 与 `journalctl` 输出等）**只能留存于操作者本机的 `umask 077` 私有目录**。仅允许将完成脱敏并通过 [第 6.5 节门禁](#65-回执模式与隐私泄漏自动门禁) 检验的 `physical-gpu-receipt.v1` JSON 及其配套 Markdown 报告归档至仓库或交付包中（并与 RC `42792ff` 的 `evidence/matrix-summary.json` 及 `evidence/coverage-136.json` 源码对照表分开存放）。

| 类别 | 公开回执中严禁出现（必须剥离／脱敏） | 允许采用的脱敏替代项 |
| --- | --- | --- |
| 机器与测试环境标识 | 主机名、FQDN、内部测试机房机器编号、机柜／资产标签、`/etc/machine-id`、`ausearch` 行首 `node=<host>` 前缀 | 完全省略（通过 `distro` + `kernel` + `vendor` + `gpu_model` + `timestamp_jst` 区分每次实测） |
| 硬件唯一身份 | GPU UUID（`GPU-xxxxxxxx-...`）、主板／VBIOS／电源序列号、完整多槽位 PCI BDF（`0000:bb:dd.f`，依 [硬件验收总则](HARDWARE-ACCEPTANCE.md) 仅保存在本地私有现场日志） | 公开产品型号 `gpu_model` + `pci_vendor_device`（`xxxx:xxxx`，如 `10de:2684`、`1002:744c`）；多卡中性编号 `gpu0`、`gpu1` |
| 网络与账号信息 | IPv4/IPv6 地址、MAC 地址、Linux 用户名、邮箱、审计日志中的 `hostname=`/`addr=`/`terminal=`/`auid=` 字段 | 仅记录枚举角色 `operator_role`（`read_only` / `isg_admin` / `root`，由 `isgctl --json whoami` 的 `monitor`/`administrator` 与 `uid=0` 映射而来，严禁填用户名） |
| 文件系统路径 | `/home/<user>/...`、私有暂存目录、Windows 个人用户目录与本地盘符路径、私有仓库绝对路径 | 仅保留文件名或标准系统路径前缀（如 `/usr/share/vulkan/icd.d/*.json`、`/etc/vulkan/icd.d/*.json`、`root:render 0660`） |
| 原始审计与系统日志 | 含主机／用户／IP 元数据的未脱敏 `audit.log` 或 `journalctl` 原始行 | 数值统计（`avc_denied`、`user_avc_count`、`audit_lost`）+ 标准化脱敏阻断标签 `observed_blockers` |

### 5.2 标准化 JSON 回执模式与校验不变量

#### 顶层结构与字段定义

- **`schema`**：固定常量 `"physical-gpu-receipt.v1"`。
- **`baseline_policy`**：`"stock-v0.4.0-baseline"` | `"post-v0.4.0-remediated"`（严格区分未修改原版 `v0.4.0` `d1ff6b9` 的基线采集与整改后复验）。
- **`provenance`**（构建与运行溯源）：
  - `isg_version`：字符串（如 `"0.4.0"`）。
  - `commit`：40 位十六进制提交哈希（正式版 `v0.4.0` 为 `"d1ff6b9b783dd977ac7f215d55495eef3990ee88"`）。
  - `core_pkg_sha256`：64 位十六进制哈希，须与 [第 2.1 节](#21-核对官方-v040d1ff6b9正式包-sha-256) 官方 `SHA256SUMS` 一致。
  - `gui_pkg_sha256`：64 位十六进制哈希，无头节点填 `null`。
  - `package_kind`：`"rpm"` | `"deb"`。
  - `operator_role`：`"read_only"` | `"isg_admin"` | `"root"`（由 `isgctl --json whoami` 与当前账号映射：`effective_role="monitor"` → `"read_only"`，`effective_role="administrator"` 且非 root → `"isg_admin"`，`uid=0` → `"root"`；严禁填用户名）。
  - `timestamp_jst`：显式带 `+09:00` 时区偏移（Asia/Tokyo JST）的 ISO-8601 时间戳。
  - `distro`：取自 `/etc/os-release` `PRETTY_NAME`。
  - `kernel`：取自 `uname -r`。
  - `selinux_mode`：`"Enforcing"` | `"Permissive"` | `"Disabled"` | `"Unavailable"`。
  - `systemd_version`：`systemctl --version` 首行。
- **`hardware_driver`**（脱敏硬件与驱动概况，零主机名／序列号／UUID）：
  - `vendor`：`"nvidia"` | `"amd"`。
  - `gpu_model`：脱敏后的公开产品型号。
  - `pci_vendor_device`：匹配 `^[0-9a-f]{4}:[0-9a-f]{4}$`（如 `"10de:2684"`、`"1002:744c"`）。
  - `driver_version`：NVIDIA 驱动分支（如 `"570.124.06"`）或 AMD 形态（`"amdgpu (kernel X.Y.Z) / Mesa A.B.C"`）。
  - `kernel_module_flavor`：`"nvidia-open"` | `"nvidia-proprietary"` | `"nouveau"` | `"amdgpu-in-tree"` | `"amdgpu-dkms"`。
  - `vulkan_icds_present`：仅含标准目录 `/usr/share/vulkan/icd.d/` 与 `/etc/vulkan/icd.d/` 下的 ICD 文件名数组（用于标识单 ICD 或多 ICD 共存）。
  - `render_node_group_mode`：格式 `"<owner>:<group> 0<octal>"`（如 `"root:render 0660"` 或 `"root:video 0660"`）。
  - `ppfeaturemask`：AMD 填十六进制字符串（如 `"0xffffffff"`），NVIDIA 必须为 `null`。
  - 可选无 PII 上下文字段：`rebar_enabled`（`bool | null`）、`display_attached`（`bool | null`）、`nvidia_drm_modeset`（`"Y" | "N" | null`）。
- **`phases`**（固定 8 键对象）：
  1. `read_only_telemetry`
  2. `drm_display`
  3. `tuning_read`
  4. `write_rejection_check`
  5. `vulkan_vram_stress`
  6. `vulkan_interconnect_stress`
  7. `stress_cancel`
  8. `nv_accept_hardware`

  每个阶段具备一致结构：
  - `status`：`"pass"` | `"fail"` | `"blocked"` | `"not_run"`。
  - `simulated`：`false` | `null`（任何 `status != "not_run"` 的实机阶段**必须**为 `false`）。
  - `metrics`：
    - `backend`：`"vulkan_hardware"` | `"vulkan_software"` | `"simulator"` | `null`。
    - `expected_min_work`：整数 | `null`。
    - `vram_gib_s`：数值（GiB/s，2³⁰）| `null`。
    - `interconnect_gb_s`：数值（十进制 GB/s，10⁹）| `null`。
    - `completed_work`：整数（已比对 32 位结果数）| `null`。
    - `data_errors`：整数 | `null`。
    - `termination_reason`：`"completed"` | `"cancelled"` | `"timed_out"` | `"gpu_hang"` | `"device_lost"` | `"driver_reset"` | `"out_of_memory"` | `"data_mismatch"` | `"worker_exit"` | `"protocol_error"` | `"unsupported"` | `"insufficient_work"` | `null`（与 `crates/isg-protocol/src/v04/mod.rs:190-203` 枚举逐项一致）。
    - `passed`：布尔 | `null`。
    - `measurement_bytes`、`measurement_elapsed_ns`、`measurement_time_basis`（`"device_timestamp"` | `"host_round_trip"` | `null`）。
    - 可选 `sub_runs`：对象数组 `{expected_min_work, vram_gib_s, interconnect_gb_s, completed_work, data_errors, termination_reason, passed}`，用于并列记录 `65536` 精确单批与 `65539` 3 字尾批对比。
    - 可选 `extra`：阶段专属脱敏统计（如 `readings_ok`/`readings_unavailable`/`readings_unsupported`、`connector_count`/`connected_count`/`enabled_count`、`accept_steps` 固定原因码与观测到的量化步进）。
  - `worker_resources`（非计算阶段各项填 `null`）：
    - `vm_hwm_kib`（`/proc/<pid>/status` `VmHWM`）、`vm_rss_kib`（峰值 `VmRSS`）、`threads`（峰值 `Threads`）、`exit_latency_ms`（从终态／取消观测到 `isg-compute@*.service` 退出且 cgroup 清空的毫秒数，对照 `EXIT_GRACE = 500 ms`），以及可选 `cgroup_memory_peak_kib`（cgroup v2 `MemoryPeak / 1024`）。
  - `audit`：
    - `window_start_jst` / `window_end_jst`（ISO-8601 `+09:00` | `null`）。
    - `avc_denied`（内核 `AVC` `avc:  denied` 计数，仅当 SELinux/auditd 不可用时为 `null`）。
    - `user_avc_count`（窗口内 `USER_AVC` 计数，用于捕获 `RefUnit` `isgd_t -> isg_compute_unit_t:service start`）。
    - `audit_lost`（`auditctl -s` 的 `lost_end - lost_start`；Enforcing 通过时必须为 `0`）。
    - `observed_blockers`：标准化脱敏阻断标签数组（如 `selinux_user_avc:isgd_t->isg_compute_unit_t:service:start`、`nvidia_icd_blocked_by_render_only_sandbox`、`mdwe_blocked_icd_jit`、`render_node_group_video_not_render`、`vram_gib_s_null_on_65539_tail_batch`、`nv_quantized_rollback_partial`）。
  - `notes`：简明脱敏事实备注。
- **`unexecuted_items`**（必填数组）：每项包含 `{item, reason, detail}`，其中 `reason` 取值限定于 `not_applicable_vendor` | `awaiting_owner_authorization` | `blocked_by_v040_baseline` | `hardware_not_present` | `out_of_scope_baseline` | `not_run_other`。
- **`redaction_verified`**：`{no_hostnames_or_lab_names, no_serials_or_uuids, no_ip_mac_or_private_paths, raw_evidence_retained_locally_only}`（须全为 `true`）。

#### 跨字段校验不变量

1. 凡 `status == "not_run"` 的阶段，**必须**在 `unexecuted_items` 中有同名 `item` 且 `simulated` 为 `null`；未测得或不可用的数值字段必须为 `null`（绝不填 `0`）。
2. 凡 `status != "not_run"` 的阶段，**必须**记录 `simulated: false`。
3. `vulkan_vram_stress` 与 `vulkan_interconnect_stress` 仅在同时满足 `backend == "vulkan_hardware"`、`termination_reason == "completed"`、`data_errors == 0`、`completed_work >= expected_min_work > 0`、`passed == true`，且当 `selinux_mode == "Enforcing"` 时 `avc_denied == 0 && audit_lost == 0` 且 `audit.observed_blockers` 不含 `selinux_user_avc:*` 拒绝的情况下才可记为 `"pass"`。
4. `vulkan_vram_stress` 必须保持 `interconnect_gb_s: null`；`vulkan_interconnect_stress` 必须保持 `vram_gib_s: null`。
5. `stress_cancel` 记为 `"pass"` 时，必须满足 `termination_reason == "cancelled"`、`passed == false` 且已确认 worker 进程与 cgroup 退出。
6. `hardware_driver.vendor == "nvidia"` 时，`ppfeaturemask` 必须为 `null`。

### 5.3 JSON 回执模板示例（合成占位模板，非实测数据）

以下为合法且可通过 [第 6.5 节自动门禁](#65-回执模式与隐私泄漏自动门禁) 校验的 `physical-gpu-receipt.v1` 合成占位模板（全部 8 阶段均为 `not_run`，不代表任何已执行的实体硬件测试结果）：

```json
{
  "schema": "physical-gpu-receipt.v1",
  "baseline_policy": "stock-v0.4.0-baseline",
  "provenance": {
    "isg_version": "0.4.0",
    "commit": "d1ff6b9b783dd977ac7f215d55495eef3990ee88",
    "core_pkg_sha256": "a623dd40a637d75a1f28b98c5e895a284c1118d08041ad012226ce72aaa8952d",
    "gui_pkg_sha256": null,
    "package_kind": "rpm",
    "operator_role": "isg_admin",
    "timestamp_jst": "2026-12-25T23:30:00+09:00",
    "distro": "Rocky Linux 9.9",
    "kernel": "5.14.0-570.el9.x86_64",
    "selinux_mode": "Enforcing",
    "systemd_version": "252 (252-46.el9)"
  },
  "hardware_driver": {
    "vendor": "amd",
    "gpu_model": "AMD Radeon RX 7900 XTX (placeholder example)",
    "pci_vendor_device": "1002:744c",
    "driver_version": "amdgpu (kernel 5.14.0) / Mesa 24.2.8",
    "kernel_module_flavor": "amdgpu-in-tree",
    "vulkan_icds_present": ["radeon_icd.x86_64.json"],
    "render_node_group_mode": "root:render 0660",
    "ppfeaturemask": "0xffffffff",
    "rebar_enabled": true,
    "display_attached": false,
    "nvidia_drm_modeset": null
  },
  "phases": {
    "read_only_telemetry": {
      "status": "not_run",
      "simulated": null,
      "metrics": {
        "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null,
        "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null,
        "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null,
        "extra": { "readings_ok": null, "readings_unavailable": null, "readings_unsupported": null }
      },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template; no physical GPU run executed."
    },
    "drm_display": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template."
    },
    "tuning_read": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template."
    },
    "write_rejection_check": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template."
    },
    "vulkan_vram_stress": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null, "sub_runs": [] },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null, "cgroup_memory_peak_kib": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template (capture both expected_min_work=65536 and 65539 in sub_runs)."
    },
    "vulkan_interconnect_stress": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null, "cgroup_memory_peak_kib": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template."
    },
    "stress_cancel": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null, "cgroup_memory_peak_kib": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "Placeholder template."
    },
    "nv_accept_hardware": {
      "status": "not_run", "simulated": null,
      "metrics": { "backend": null, "expected_min_work": null, "vram_gib_s": null, "interconnect_gb_s": null, "completed_work": null, "data_errors": null, "termination_reason": null, "passed": null, "measurement_bytes": null, "measurement_elapsed_ns": null, "measurement_time_basis": null },
      "worker_resources": { "vm_hwm_kib": null, "vm_rss_kib": null, "threads": null, "exit_latency_ms": null },
      "audit": { "window_start_jst": null, "window_end_jst": null, "avc_denied": null, "user_avc_count": null, "audit_lost": null, "observed_blockers": [] },
      "notes": "AMD host: not applicable under stock v0.4.0 (accept --hardware requires NVML)."
    }
  },
  "unexecuted_items": [
    { "item": "read_only_telemetry", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "drm_display", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "tuning_read", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "write_rejection_check", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "vulkan_vram_stress", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "vulkan_interconnect_stress", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "stress_cancel", "reason": "not_run_other", "detail": "Schema template example; pending physical host execution." },
    { "item": "nv_accept_hardware", "reason": "not_applicable_vendor", "detail": "Stock v0.4.0 isgctl accept --hardware requires NVML (accept.rs:209-214)." },
    { "item": "gui_desktop_x11_wayland", "reason": "out_of_scope_baseline", "detail": "Headless node (gui_pkg_sha256 is null)." },
    { "item": "psu_hid_provider", "reason": "hardware_not_present", "detail": "No supported physical HID PSU attached." }
  ],
  "redaction_verified": {
    "no_hostnames_or_lab_names": true,
    "no_serials_or_uuids": true,
    "no_ip_mac_or_private_paths": true,
    "raw_evidence_retained_locally_only": true
  }
}
```

### 5.4 配套 Markdown 验收报告模板

每份脱敏 JSON 回执应配套归档一份同名的 Markdown 摘要报告：

```markdown
# ISG 实体 GPU 验收回执报告（`physical-gpu-receipt.v1`）

> **基线策略**：`stock-v0.4.0-baseline`（未修改原版 `v0.4.0` `d1ff6b9` 实机基线采集）
> **脱敏声明**：本报告为脱敏回执——主机名、测试环境机器编号、序列号、GPU UUID、完整 PCI BDF、IP 地址与私有目录路径均已省略，仅保存在本地 `umask 077` 现场日志中。

## 1. 构建与运行溯源（`provenance`）

| 字段 | 实测值 |
| --- | --- |
| `isg_version` / `commit` | `0.4.0` / `d1ff6b9b783dd977ac7f215d55495eef3990ee88` |
| `core_pkg_sha256`（`rpm`/`deb`） | `<64-hex>`（已核对官方 `v0.4.0` `SHA256SUMS`） |
| `gui_pkg_sha256` | `<64-hex 或 null（无头节点）>` |
| `timestamp_jst` | `<YYYY-MM-DDTHH:MM:SS+09:00>` |
| `distro` / `kernel` | `<PRETTY_NAME>` / `<uname -r>` |
| `selinux_mode` / `systemd_version` | `<Enforcing|Permissive|Disabled|Unavailable>` / `<systemd 版本>` |
| `operator_role` | `<read_only|isg_admin|root>`（`monitor`→`read_only`，非 root `administrator`→`isg_admin`，`uid=0`→`root`；严禁填用户名） |

## 2. 脱敏硬件与驱动概况（`hardware_driver`）

| 字段 | 实测值 |
| --- | --- |
| `vendor` / `gpu_model` | `<nvidia|amd>` / `<公开 GPU 型号>` |
| `pci_vendor_device` | `<xxxx:xxxx>` |
| `driver_version` / `kernel_module_flavor` | `<驱动版本>` / `<nvidia-open|nvidia-proprietary|amdgpu-in-tree|amdgpu-dkms>` |
| `vulkan_icds_present` | `<如 radeon_icd.x86_64.json>` |
| `render_node_group_mode` | `<如 root:render 0660>` |
| `ppfeaturemask`（仅 AMD） | `<0x... 或 null>` |

## 3. 分阶段结果汇总（`phases`）

| 阶段 | `status` | `backend` | `vram_gib_s` (2³⁰) | `interconnect_gb_s` (10⁹) | `completed_work` / `data_errors` | `termination_reason` | Worker `VmHWM` / `VmRSS` (KiB) / `Threads` | `exit_latency_ms` | Audit `AVC` / `USER_AVC` / `lost` |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `read_only_telemetry` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `drm_display` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `tuning_read` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `write_rejection_check` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `vulkan_vram_stress` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `vulkan_interconnect_stress` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `stress_cancel` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |
| `nv_accept_hardware` | `not_run` | `-` | `-` | `-` | `-` | `-` | `-` | `-` | `-` |

## 4. 观测到的阻断项与原版 v0.4.0 基线诊断记录

- 逐条列出 `audit.observed_blockers` 中的脱敏标签（如 `selinux_user_avc:isgd_t->isg_compute_unit_t:service:start`、`nvidia_icd_blocked_by_render_only_sandbox`、`vram_gib_s_null_on_65539_tail_batch`、`nv_quantized_rollback_partial`）以及 `65536` 与 `65539` 尾批实测对比。

## 5. 未执行项目清单（`unexecuted_items`，严禁省略）

| 项目 | 原因码 | 说明 |
| --- | --- | --- |
| `<阶段或能力项>` | `<not_applicable_vendor|awaiting_owner_authorization|blocked_by_v040_baseline|hardware_not_present|out_of_scope_baseline|not_run_other>` | `<简明脱敏说明>` |

## 6. 脱敏门禁签收核对

- [ ] 不含主机名、FQDN、`/etc/machine-id` 或内部测试环境机器编号
- [ ] 不含 GPU UUID、板卡／电源序列号或完整 PCI BDF
- [ ] 不含 IP／MAC 地址、用户名或私有 `/home/...` 路径
- [ ] 原始现场日志仅保留在本地 `umask 077` 目录；配套 JSON 已通过第 6.5 节自动门禁检查
```

---

## 6. 只读 Linux 采集脚本与回执自动校验门禁

以下全部脚本严格执行**零系统状态变更**（不调用 `setenforce`、不调用 `auditctl -m`、不修改 systemd 单元、不执行 GPU 写入），且兼容 EL8+ 与 Ubuntu 22.04+ 默认 Python 3 环境。请在 `umask 077` 创建的私有现场目录中运行。

### 6.1 只读溯源与脱敏硬件／驱动探针

```bash
#!/usr/bin/env bash
# 严格只读：采集脱敏 provenance 与 hardware_driver JSON 片段。
# BDF 仅在内存中用于定位 sysfs 与 nvidia-smi，绝不输出到脱敏 JSON。
# 可选：将 CORE_PKG_PATH / GUI_PKG_PATH 指向已安装 .rpm/.deb 文件以自动计算 SHA-256。
set -euo pipefail
: "${BDF:?请将 BDF 设为目标卡完整 PCI 地址（如 0000:01:00.0；仅本地读取，不写入回执）}"

python3 -B - "$BDF" "${CORE_PKG_PATH:-}" "${GUI_PKG_PATH:-}" <<'PY'
import glob, grp, hashlib, json, os, pwd, re, shutil, stat, subprocess, sys
from datetime import datetime, timedelta, timezone

bdf, core_pkg, gui_pkg = sys.argv[1:4]

def run(cmd):
    if not shutil.which(cmd[0]):
        return None
    p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True)
    return p.stdout.strip() if p.returncode == 0 else None

def sha256_file(path):
    if not path or not os.path.isfile(path):
        return None
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(131072), b""):
            h.update(chunk)
    return h.hexdigest()

def read_text(path):
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read().strip()
    except OSError:
        return None

os_rel = {}
for line in (read_text("/etc/os-release") or "").splitlines():
    if "=" in line and not line.startswith("#"):
        k, v = line.split("=", 1)
        os_rel[k] = v.strip().strip('"')

is_rpm = shutil.which("rpm") is not None and run(["rpm", "-q", "isg"]) is not None
pkg_kind = "rpm" if is_rpm else ("deb" if shutil.which("dpkg-query") else None)
isg_ver = (run(["rpm", "-q", "--qf", "%{VERSION}", "isg"]) if is_rpm
           else run(["dpkg-query", "-W", "-f=${Version}", "isg"]))

sysfs_dev = f"/sys/bus/pci/devices/{bdf}"
ven = re.sub(r"^0x", "", (read_text(f"{sysfs_dev}/vendor") or "").lower())
dev = re.sub(r"^0x", "", (read_text(f"{sysfs_dev}/device") or "").lower())
vendor = {"10de": "nvidia", "1002": "amd"}.get(ven)

render_mode = None
for rn in sorted(glob.glob(f"{sysfs_dev}/drm/renderD*")):
    dev_path = f"/dev/dri/{os.path.basename(rn)}"
    if os.path.exists(dev_path):
        st = os.stat(dev_path)
        owner = pwd.getpwuid(st.st_uid).pw_name
        group = grp.getgrgid(st.st_gid).gr_name
        render_mode = f"{owner}:{group} 0{stat.S_IMODE(st.st_mode):03o}"
        break

icds = sorted({
    os.path.basename(p)
    for d in ("/usr/share/vulkan/icd.d", "/etc/vulkan/icd.d")
    for p in glob.glob(f"{d}/*.json")
})

gpu_model = driver_ver = kmod_flavor = ppfeaturemask = nv_modeset = None
if vendor == "nvidia":
    q = run(["nvidia-smi", "-i", bdf, "--query-gpu=name,driver_version", "--format=csv,noheader"])
    if q and "," in q:
        gpu_model, driver_ver = [x.strip() for x in q.split(",", 1)]
    lic = run(["modinfo", "-F", "license", "nvidia"]) or ""
    kmod_flavor = "nvidia-open" if ("MIT" in lic or "GPL" in lic) else "nvidia-proprietary"
    nv_modeset = read_text("/sys/module/nvidia_drm/parameters/modeset")
elif vendor == "amd":
    lspci_out = run(["lspci", "-s", bdf, "-mm"]) or ""
    m = re.findall(r'"([^"]+)"', lspci_out)
    gpu_model = m[2] if len(m) >= 3 else "AMD GPU (see lspci)"
    mesa = (run(["dpkg-query", "-W", "-f=${Version}", "mesa-vulkan-drivers"])
            or run(["rpm", "-q", "--qf", "%{VERSION}", "mesa-vulkan-drivers"]))
    driver_ver = f"amdgpu (kernel {os.uname().release})" + (f" / Mesa {mesa}" if mesa else "")
    kmod_ver = run(["modinfo", "-F", "version", "amdgpu"])
    kmod_flavor = "amdgpu-dkms" if kmod_ver else "amdgpu-in-tree"
    raw_pp = read_text("/sys/module/amdgpu/parameters/ppfeaturemask")
    if raw_pp is not None:
        ppfeaturemask = hex(int(raw_pp, 0)) if re.fullmatch(r"(?:0x)?[0-9a-fA-F]+", raw_pp) else raw_pp

jst = timezone(timedelta(hours=9))
systemd_line = (run(["systemctl", "--version"]) or "").splitlines()
selinux = run(["getenforce"]) or "Unavailable"

out = {
    "provenance": {
        "isg_version": isg_ver,
        # 对应已核验的正式版 v0.4.0 包；若复测发布后修复包请替换为实际构建提交
        "commit": "d1ff6b9b783dd977ac7f215d55495eef3990ee88",
        "core_pkg_sha256": sha256_file(core_pkg),
        "gui_pkg_sha256": sha256_file(gui_pkg),
        "package_kind": pkg_kind,
        "timestamp_jst": datetime.now(jst).isoformat(timespec="seconds"),
        "distro": os_rel.get("PRETTY_NAME"),
        "kernel": os.uname().release,
        "selinux_mode": selinux,
        "systemd_version": systemd_line[0] if systemd_line else None,
    },
    "hardware_driver": {
        "vendor": vendor,
        "gpu_model": gpu_model,
        "pci_vendor_device": f"{ven}:{dev}" if (len(ven) == 4 and len(dev) == 4) else None,
        "driver_version": driver_ver,
        "kernel_module_flavor": kmod_flavor,
        "vulkan_icds_present": icds,
        "render_node_group_mode": render_mode,
        "ppfeaturemask": ppfeaturemask,
        "nvidia_drm_modeset": nv_modeset,
    },
}
print(json.dumps(out, indent=2))
PY
```

### 6.2 只读工作进程资源与退出延迟采样器

在启动 `isgctl --json stress start ...` **之前**于另一终端执行本采样器（若 `/proc` 挂载了 `hidepid=1/2` 则使用 `sudo`）。采样器以 20 ms 间隔只读轮询 `isg-compute` 进程的 `/proc/<pid>/status`（`VmHWM`、`VmRSS`、`Threads`）、记录 cgroup v2 `MemoryPeak`，并测定从工作进程退出到 `isg-compute@*.service` 完全离开 `activating/active/deactivating` 的 `exit_latency_ms`（对照 `EXIT_GRACE = 500 ms`）：

```bash
#!/usr/bin/env bash
# 严格只读工作进程资源采样器：
# 用法：sudo bash sample-worker.sh [TIMEOUT_SECS] > worker-resources.json
set -euo pipefail
TIMEOUT_SECS="${1:-45}"

python3 -B - "$TIMEOUT_SECS" <<'PY'
import json, os, pwd, re, subprocess, sys, time

timeout_s = float(sys.argv[1])
compute_uid = pwd.getpwnam("isg-compute").pw_uid
deadline = time.monotonic() + timeout_s

seen_pids = set()
peak_hwm = peak_rss = peak_threads = None
samples = 0
last_seen_ns = None
exit_start_ns = None
exit_done_ns = None

def now_ns():
    return int(time.monotonic() * 1e9)

def find_workers():
    pids = []
    for entry in os.listdir("/proc"):
        if not entry.isdigit():
            continue
        pid = int(entry)
        try:
            st = os.stat(f"/proc/{pid}")
            if st.st_uid != compute_uid:
                continue
            with open(f"/proc/{pid}/comm", "r", encoding="utf-8") as f:
                if f.read().strip().startswith("isg-compute"):
                    pids.append(pid)
        except OSError:
            continue
    return pids

def read_status(pid):
    res = {}
    with open(f"/proc/{pid}/status", "r", encoding="utf-8") as f:
        for line in f:
            for key in ("VmHWM", "VmRSS", "Threads"):
                if line.startswith(key + ":"):
                    m = re.search(r"(\d+)", line)
                    if m:
                        res[key] = int(m.group(1))
    return res

def active_compute_units():
    p = subprocess.run(
        ["systemctl", "list-units", "--type=service", "--state=activating,active,deactivating",
         "--no-legend", "--no-pager", "isg-compute@*.service"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True,
    )
    return [line.split()[0] for line in p.stdout.splitlines() if line.strip()]

def cgroup_memory_peak_kib(unit):
    p = subprocess.run(
        ["systemctl", "show", unit, "-p", "MemoryPeak", "--value"],
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True,
    )
    val = p.stdout.strip()
    if val.isdigit() and int(val) < (1 << 62):
        return int(val) // 1024
    return None

observed_units = set()
peak_cg_kib = None

while time.monotonic() < deadline:
    pids = find_workers()
    units = active_compute_units()
    observed_units.update(units)
    for u in units:
        cg = cgroup_memory_peak_kib(u)
        if cg is not None:
            peak_cg_kib = cg if peak_cg_kib is None else max(peak_cg_kib, cg)
    if pids:
        for pid in pids:
            seen_pids.add(pid)
            try:
                info = read_status(pid)
            except OSError:
                continue
            samples += 1
            last_seen_ns = now_ns()
            if "VmHWM" in info:
                peak_hwm = info["VmHWM"] if peak_hwm is None else max(peak_hwm, info["VmHWM"])
            if "VmRSS" in info:
                peak_rss = info["VmRSS"] if peak_rss is None else max(peak_rss, info["VmRSS"])
            if "Threads" in info:
                peak_threads = info["Threads"] if peak_threads is None else max(peak_threads, info["Threads"])
    elif seen_pids:
        if exit_start_ns is None:
            exit_start_ns = last_seen_ns or now_ns()
        if not units:
            exit_done_ns = now_ns()
            break
    time.sleep(0.02)

for u in observed_units:
    cg = cgroup_memory_peak_kib(u)
    if cg is not None:
        peak_cg_kib = cg if peak_cg_kib is None else max(peak_cg_kib, cg)

exit_ms = round((exit_done_ns - exit_start_ns) / 1e6, 2) if (exit_start_ns and exit_done_ns) else None
print(json.dumps({
    "worker_resources": {
        "vm_hwm_kib": peak_hwm,
        "vm_rss_kib": peak_rss,
        "threads": peak_threads,
        "exit_latency_ms": exit_ms,
        "cgroup_memory_peak_kib": peak_cg_kib,
    },
    "sampler_meta": {
        "samples_collected": samples,
        "worker_observed": bool(seen_pids),
    },
}, indent=2))
PY
```

### 6.3 只读 SELinux ausearch 与 auditctl 审计窗口采集器

本工具使用与 `scripts/test-package.sh:4`（`export LC_ALL=C`）一致的 `LC_ALL=C` 时间格式，并在 `sudo` 调用中显式传递 `env LC_ALL=C` 以防宿主机已有 `LC_ALL` 环境变量覆盖或 `sudo` `env_reset` 影响时间解析；全程不调用 `auditctl -m` 注入标记，并在提取阻断标签前剥离行首 `node=<host>` 等主机元数据：

```sh
# --- 阶段前：记录只读审计起始锚点 ---
WINDOW_START_JST=$(TZ=Asia/Tokyo date -Iseconds)
AUDIT_START=$(LC_ALL=C date '+%x %T')
AUDIT_START_DATE=${AUDIT_START%% *}
AUDIT_START_TIME=${AUDIT_START#* }
LOST_START=$(sudo auditctl -s 2>/dev/null | awk '$1 == "lost" {print $2}' || true)

# ... 在此处执行当前验收阶段命令 ...

# --- 阶段后：等待 1 秒让 auditd 落盘并输出脱敏审计 JSON ---
sleep 1
WINDOW_END_JST=$(TZ=Asia/Tokyo date -Iseconds)
AUDIT_END=$(LC_ALL=C date '+%x %T')
AUDIT_END_DATE=${AUDIT_END%% *}
AUDIT_END_TIME=${AUDIT_END#* }
LOST_END=$(sudo auditctl -s 2>/dev/null | awk '$1 == "lost" {print $2}' || true)

python3 -B - "$WINDOW_START_JST" "$WINDOW_END_JST" \
  "$AUDIT_START_DATE" "$AUDIT_START_TIME" "$AUDIT_END_DATE" "$AUDIT_END_TIME" \
  "${LOST_START:-}" "${LOST_END:-}" <<'PY'
import json, re, shutil, subprocess, sys

ws, we, sd, st, ed, et, ls_raw, le_raw = sys.argv[1:9]
selinux = (subprocess.run(["getenforce"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, universal_newlines=True)
           if shutil.which("getenforce") else None)
selinux_mode = selinux.stdout.strip() if (selinux and selinux.returncode == 0) else "Unavailable"

if selinux_mode == "Unavailable" or not shutil.which("ausearch"):
    print(json.dumps({
        "audit": {
            "window_start_jst": ws, "window_end_jst": we,
            "avc_denied": None, "user_avc_count": None, "audit_lost": None,
            "observed_blockers": [],
        }
    }, indent=2))
    sys.exit(0)

proc = subprocess.run(
    ["sudo", "env", "LC_ALL=C", "ausearch", "--input-logs", "--raw",
     "--start", sd, st, "--end", ed, et, "-m", "AVC,USER_AVC"],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE, universal_newlines=True,
)
# ausearch 返回 1 表示窗口内无匹配记录；>=2 为读取失败
if proc.returncode not in (0, 1):
    raise SystemExit(f"ausearch failed (rc={proc.returncode}): {proc.stderr.strip()}")

avc_denied = 0
user_avc = 0
blockers = set()
for line in proc.stdout.split("\n"):
    line = re.sub(r"^node=\S+\s+", "", line)
    if "type=AVC " in line and re.search(r"avc:\s+denied", line):
        avc_denied += 1
        sc = re.search(r"scontext=[^:\s]+:[^:\s]+:([^:\s]+)", line)
        tc = re.search(r"tcontext=[^:\s]+:[^:\s]+:([^:\s]+)", line)
        cl = re.search(r"tclass=([A-Za-z0-9_]+)", line)
        pm = re.search(r"avc:\s+denied\s+\{\s*([^}]+)\s*\}", line)
        if sc and tc and cl and pm:
            blockers.add(f"selinux_avc:{sc.group(1)}->{tc.group(1)}:{cl.group(1)}:{pm.group(1).strip().replace(' ', ',')}")
    elif "type=USER_AVC " in line:
        user_avc += 1
        if re.search(r"avc:\s+denied", line):
            sc = re.search(r"scontext=[^:\s]+:[^:\s]+:([^:\s]+)", line)
            tc = re.search(r"tcontext=[^:\s]+:[^:\s]+:([^:\s]+)", line)
            cl = re.search(r"tclass=([A-Za-z0-9_]+)", line)
            pm = re.search(r"avc:\s+denied\s+\{\s*([^}]+)\s*\}", line)
            if sc and tc and cl and pm:
                blockers.add(f"selinux_user_avc:{sc.group(1)}->{tc.group(1)}:{cl.group(1)}:{pm.group(1).strip().replace(' ', ',')}")
        elif "received policyload notice" in line:
            blockers.add("dbus_policyload_notice")

audit_lost = (int(le_raw) - int(ls_raw)) if (ls_raw.isdigit() and le_raw.isdigit()) else None
print(json.dumps({
    "audit": {
        "window_start_jst": ws,
        "window_end_jst": we,
        "avc_denied": avc_denied,
        "user_avc_count": user_avc,
        "audit_lost": audit_lost,
        "observed_blockers": sorted(blockers),
    }
}, indent=2))
PY
```

### 6.4 只读 v0.4 帧式 JSON-RPC 调优探针

对任意已选定目标 `BDF` 执行一次只读 `gpu.inventory` + 厂商对应的 `amd.tuning.read`（AMD）或 `vf.read`（NVIDIA，`"domain": "graphics"`, `"table": "current"`），并在打印摘要前自动剥离原始 BDF 与 UUID：

```sh
python3 -B - "${ISG_SOCKET:-/run/isg/isgd.sock}" "$BDF" <<'PY'
import json, socket, struct, sys

sock_path, bdf = sys.argv[1], sys.argv[2]

def rpc(method, params):
    payload = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params},
                         separators=(",", ":")).encode("utf-8")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(15)
        s.connect(sock_path)
        s.sendall(struct.pack(">I", len(payload)) + payload)
        with s.makefile("rb") as r:
            hdr = r.read(4)
            assert len(hdr) == 4, "truncated reply header"
            (n,) = struct.unpack(">I", hdr)
            assert 1 <= n <= 65536, f"invalid frame length {n}"
            body = r.read(n)
            assert len(body) == n, "truncated reply body"
            return json.loads(body.decode("utf-8"))

inv = rpc("gpu.inventory", {"device": bdf, "require_sim": False})
binding = inv["result"]["devices"][0]["binding"]
if binding["vendor"] == "amd":
    method = "amd.tuning.read"
    params = {"binding": binding, "require_sim": False}
else:
    method = "vf.read"
    params = {"binding": binding, "domain": "graphics", "table": "current", "require_sim": False}
reply = rpc(method, params)

summary = {
    "method": method,
    "vendor": binding["vendor"],
    "simulated": reply.get("result", {}).get("simulated"),
    "ok": "result" in reply,
    "error_code": reply.get("error", {}).get("code"),
    "error_message": reply.get("error", {}).get("message"),
}
print(json.dumps(summary, indent=2))
PY
```

### 6.5 回执模式与隐私泄漏自动门禁

在保存、提交或共享任何 `physical-gpu-receipt.v1` JSON 文件之前必须运行以下只读门禁脚本；若任何模式不变量违规，或序列化文本中检出本机主机名、GPU UUID、完整 PCI BDF、IPv4 地址、`node=` 前缀、`/home/...` 或带盘符的个人路径，脚本将返回非零退出码并拒绝放行：

```sh
python3 -B - receipt.json <<'PY'
import json, re, socket, sys

doc = json.load(open(sys.argv[1], encoding="utf-8"))
PHASES = (
    "read_only_telemetry", "drm_display", "tuning_read", "write_rejection_check",
    "vulkan_vram_stress", "vulkan_interconnect_stress", "stress_cancel", "nv_accept_hardware",
)
VALID_STATUS = {"pass", "fail", "blocked", "not_run"}
VALID_TERM = {
    None, "completed", "cancelled", "timed_out", "gpu_hang", "device_lost",
    "driver_reset", "out_of_memory", "data_mismatch", "worker_exit",
    "protocol_error", "unsupported", "insufficient_work",
}

VALID_UNEXEC_REASONS = {
    "not_applicable_vendor",
    "awaiting_owner_authorization",
    "blocked_by_v040_baseline",
    "hardware_not_present",
    "out_of_scope_baseline",
    "not_run_other",
}

errors = []
if doc.get("schema") != "physical-gpu-receipt.v1":
    errors.append("schema must be physical-gpu-receipt.v1")
if doc.get("baseline_policy") not in ("stock-v0.4.0-baseline", "post-v0.4.0-remediated"):
    errors.append("baseline_policy must be stock-v0.4.0-baseline or post-v0.4.0-remediated")
prov = doc.get("provenance", {})
if not str(prov.get("timestamp_jst", "")).endswith("+09:00"):
    errors.append("provenance.timestamp_jst must use +09:00")
if prov.get("operator_role") not in ("read_only", "isg_admin", "root"):
    errors.append("provenance.operator_role must be read_only, isg_admin, or root")
if not isinstance(prov.get("commit"), str) or not re.fullmatch(r"[0-9a-f]{40}", prov["commit"]):
    errors.append("provenance.commit must be 40 lowercase hex chars")
if not isinstance(prov.get("core_pkg_sha256"), str) or not re.fullmatch(r"[0-9a-f]{64}", prov["core_pkg_sha256"]):
    errors.append("provenance.core_pkg_sha256 must be 64 lowercase hex chars")
gui_sha = prov.get("gui_pkg_sha256")
if gui_sha is not None and (not isinstance(gui_sha, str) or not re.fullmatch(r"[0-9a-f]{64}", gui_sha)):
    errors.append("provenance.gui_pkg_sha256 must be null or 64 lowercase hex chars")
hw = doc.get("hardware_driver", {})
if hw.get("vendor") not in ("nvidia", "amd"):
    errors.append("hardware_driver.vendor must be nvidia or amd")
if not re.fullmatch(r"[0-9a-f]{4}:[0-9a-f]{4}", str(hw.get("pci_vendor_device", ""))):
    errors.append("hardware_driver.pci_vendor_device must match xxxx:xxxx")
if hw.get("vendor") == "nvidia" and hw.get("ppfeaturemask") is not None:
    errors.append("hardware_driver.ppfeaturemask must be null for nvidia")

unexec_raw = doc.get("unexecuted_items")
if not isinstance(unexec_raw, list):
    errors.append("unexecuted_items must be a list")
    unexec_items = set()
else:
    unexec_items = set()
    for idx, x in enumerate(unexec_raw):
        if not isinstance(x, dict):
            errors.append(f"unexecuted_items[{idx}] must be an object")
            continue
        unexec_items.add(x.get("item"))
        if x.get("reason") not in VALID_UNEXEC_REASONS:
            errors.append(f"unexecuted_items[{idx}].reason invalid: {x.get('reason')!r}")

phases = doc.get("phases", {})
for name in PHASES:
    if name not in phases:
        errors.append(f"missing phase: {name}")
        continue
    p = phases[name]
    st = p.get("status")
    if st not in VALID_STATUS:
        errors.append(f"{name}: invalid status {st!r}")
    if st == "not_run":
        if name not in unexec_items:
            errors.append(f"{name}: not_run phase must be listed in unexecuted_items")
        if p.get("simulated") is not None:
            errors.append(f"{name}: not_run phase must have simulated=null")
    elif p.get("simulated") is not False:
        errors.append(f"{name}: executed physical phase must have simulated=false")
    m = p.get("metrics", {})
    if m.get("termination_reason") not in VALID_TERM:
        errors.append(f"{name}: invalid termination_reason")
    if name in ("vulkan_vram_stress", "vulkan_interconnect_stress") and st == "pass":
        audit = p.get("audit", {})
        avc_denied = audit.get("avc_denied")
        audit_lost = audit.get("audit_lost")
        user_avc_denied = any(
            str(b).startswith("selinux_user_avc:")
            for b in (audit.get("observed_blockers") or [])
        )
        enforcing_bad = (
            prov.get("selinux_mode") == "Enforcing"
            and (
                type(avc_denied) is not int or avc_denied != 0
                or type(audit_lost) is not int or audit_lost != 0
                or user_avc_denied
            )
        )
        emw = m.get("expected_min_work")
        cw = m.get("completed_work")
        de = m.get("data_errors")
        if (
            m.get("backend") != "vulkan_hardware"
            or m.get("termination_reason") != "completed"
            or type(de) is not int or de != 0
            or m.get("passed") is not True
            or type(emw) is not int or emw <= 0
            or type(cw) is not int or cw < emw
            or enforcing_bad
        ):
            errors.append(f"{name}: pass invariant violated")
    if name == "vulkan_vram_stress" and m.get("interconnect_gb_s") is not None:
        errors.append(f"{name}: interconnect_gb_s must be null on vram workload")
    if name == "vulkan_interconnect_stress" and m.get("vram_gib_s") is not None:
        errors.append(f"{name}: vram_gib_s must be null on interconnect workload")
    if name == "stress_cancel" and st == "pass":
        if m.get("termination_reason") != "cancelled" or m.get("passed") is not False:
            errors.append(f"{name}: cancel pass invariant violated")

rv = doc.get("redaction_verified", {})
for flag in ("no_hostnames_or_lab_names", "no_serials_or_uuids",
             "no_ip_mac_or_private_paths", "raw_evidence_retained_locally_only"):
    if rv.get(flag) is not True:
        errors.append(f"redaction_verified.{flag} must be true")

raw = json.dumps(doc, ensure_ascii=False)
host = socket.gethostname()
if host and host != "localhost" and host in raw:
    errors.append("PII_LEAK: local hostname detected")
for label, pat in (
    ("gpu_uuid", r"\bGPU-[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-"),
    ("pci_bdf", r"\b[0-9a-fA-F]{4,8}:[0-9a-fA-F]{2}:[0-9a-fA-F]{2}\.[0-7]\b"),
    ("ipv4", r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"),
    ("private_path", r"(?:/home/[^/\s\"']+|\b[A-Za-z]:(?:\\\\|/)[^\"\s]+)"),
    ("audit_node", r"\bnode=\S+"),
):
    if re.search(pat, raw):
        errors.append(f"PII_LEAK: {label}")

if errors:
    raise SystemExit("RECEIPT VALIDATION FAILED:\n- " + "\n- ".join(errors))
print("OK: physical-gpu-receipt.v1 schema + privacy gate passed.")
PY
```
