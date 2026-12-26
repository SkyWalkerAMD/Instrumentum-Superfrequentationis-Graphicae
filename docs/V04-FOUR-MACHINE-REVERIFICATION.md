# ISG v0.4.0 最终发布资产四机复验操作手册

- **修订日期**：2026-12-26（JST，UTC+9）
- **目标版本**：`v0.4.0` · 正式提交 `d1ff6b9b783dd977ac7f215d55495eef3990ee88` · 附注标签对象 `55a747e6a961d1bfd4441472f9a0f5f34afeae02` · 发布时间 `2026-12-23T08:56:47Z`
- **升级基线**：`v0.3.0` · 提交 `186fae38009b37f09c13878bc8bbdcd6b84f2c3c` · 附注标签对象 `9c976a127f52ff989885896366872634190986ea` · `SHA256SUMS` 摘要 `90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`
- **目标矩阵**：Rocky Linux 8.10（`rocky8`，SELinux Enforcing，systemd 239）、Rocky Linux 9.9（`rocky9`，SELinux Enforcing，systemd 252）、Rocky Linux 10.3（`rocky10`，SELinux Enforcing，systemd 257）、Ubuntu 24.04（`ubuntu24.04`，systemd 255）
- **范围边界与源码行号口径**：本手册采用**离线自管四台一次性虚拟机**复验已发布的原版 `v0.4.0`（`d1ff6b9`）最终资产，**不启用** GitHub Actions 自托管 `full_rhel` 矩阵（`workflow_dispatch` 的 `full_rhel` 选项保持关闭）。文中凡标注源码行号（如 `rehearse-v04.py:*`、`test-installed-compute.py:*`、`test-package.sh:*`、`test-package-audit.py:*`、`isg.te 1.2`、`isg.spec:*`）以及 `v04_e2e.py` 5 项用例统计，均严格对应已封存的 **`v0.4.0`（`d1ff6b9`）源码包（`isg-0.4.0-src.tar.gz`）**；在当前 `HEAD`（`v0.5.0` 预发布筹备分支）上，`scripts/rehearse-v04.py` 已收敛为调用 [`scripts/rehearse-release.py`](../scripts/rehearse-release.py) 的固定 `0.4.0`/`0.3.0` 向后兼容封装，`packaging/selinux/isg.te` 已升级至 `1.3`（已显式向 `init_t` 授予 `isg_service_runtime:dir` `mounton`），且 `tests/v04_e2e.py` 已扩充至 10+ 项用例。若需演练 `v0.5.0` 预发布候选包（`v0.4.0 -> 0.5.0 -> v0.4.0` 与 `v0.3.0 -> 0.5.0 -> v0.3.0`），请使用 [`scripts/rehearse-release.py`](../scripts/rehearse-release.py) 并参阅 [0.5 预发布说明](V05-PRERELEASE-NOTES.md)。本手册不替代实体 NVIDIA/AMD GPU 实卡验收；实卡验收另见 [HARDWARE-ACCEPTANCE.md](HARDWARE-ACCEPTANCE.md) 与 [V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md)。

相关文档与脚本：[v0.4 打包与验收说明](V04-PACKAGING.md) · [0.5 预发布说明](V05-PRERELEASE-NOTES.md) · [v0.4 交接与净室审计](audits/10-v04-handoff-and-cleanroom-audit.md) · [v0.4 实卡 GPU 验收方案](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) · [v0.4 发布后整改设计](V04-POST-RELEASE-REMEDIATION-DESIGN.md) · [构建与包测试](../scripts/README.md) · [参数化预演入口](../scripts/rehearse-release.py) · [v0.4 兼容预演入口](../scripts/rehearse-v04.py) · [生命周期测试入口](../scripts/test-package.sh) · [审计核验器](../scripts/test-package-audit.py) · [安装态工作进程测试](../scripts/test-installed-compute.py)

---

## 1. 为什么必须以最终发布资产补跑四机复验

### 1.1 RC 104/104 与最终发布提交 `d1ff6b9` 的证据区别

此前在 Rocky Linux 8.10、9.9、10.3（SELinux Enforcing）与 Ubuntu 24.04 上完成的本地四机 `104/104`（每台 `26/26`：`v04=5` + `process=18` + `installed-unit=1` + `systemd=2`，涵盖 `v0.3.0 -> v0.4.0 -> v0.3.0` 往返、全新核心安装与运行态卸载）属于**修复前的 RC 提交 `42792ffeaa643d8d3f117622916288e8c30ad8d1`**（归档于历史交接回执 `evidence/matrix-summary.json`），不能作为正式发布提交 `d1ff6b9` 最终安装包的放行依据。

在首轮托管 CI（运行 `50988415335`）的 Ubuntu 22.04 虚拟机安装测试中，暴露出仅依赖 `TemporaryFileSystem=/run:ro` 时计算工作进程仍可见控制套接字且只读挂载不阻止 Unix 套接字 `connect()`。最终提交 `d1ff6b9` 相对 `42792ff` 修改了两个文件（可通过 `git diff 42792ffeaa643d8d3f117622916288e8c30ad8d1..d1ff6b9b783dd977ac7f215d55495eef3990ee88` 复核）：

1. **[`packaging/systemd/isg-compute@.service`](../packaging/systemd/isg-compute@.service)**（`d1ff6b9` 第 44–46 行）：在 `TemporaryFileSystem=/run:ro` 与 `BindReadOnlyPaths=-/run/udev/data` 之后新增独立屏蔽指令：
   ```ini
   # Mask the socket directories independently of the parent mount. A read-only
   # view of a host socket still permits connect(). Activation uses only fd 3.
   InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus
   ```
2. **[`scripts/test-installed-compute.py`](../scripts/test-installed-compute.py)**（`d1ff6b9` 第 94–100 行）：将 `run/isg-sim/device.sock` 加入命名空间屏蔽断言列表，并将原 `not os.path.lexists(...)` 检查收紧为显式 `(root / hidden).lstat()` 且**仅接受 `FileNotFoundError`**（若路径以不可访问的占位节点存在而抛出 `PermissionError`/`EACCES`，直接判失败）。

### 1.2 托管 CI 的覆盖边界（EL 系 0 次 systemd / Enforcing 实测）

正式提交 `d1ff6b9` 通过了全部托管 GitHub Actions 检查（开发分支运行 `51281415719` 15/15、主分支运行 `51285041715` 15/15、标签运行 `51288594215` 17/17，0 警告、0 注释，且主分支与标签的五个 ELF 逐字节一致），但托管 CI 的覆盖存在结构性缺口：

| 平台类别 | 托管 CI 实际执行环境 | 是否覆盖 systemd 激活与 `InaccessiblePaths` | 是否覆盖 SELinux Enforcing 与 `auditd` |
| --- | --- | --- | --- |
| Ubuntu 22.04 / 24.04 / 26.04 | GitHub Actions Ubuntu VM（`--systemd`） | 是 | 否（无 Enforcing / 内部无 `auditd`） |
| Rocky 8 / 9 / 10 | Docker 用户空间容器（无 PID 1 systemd） | **否（0 覆盖）** | **否（0 覆盖）** |
| RHEL UBI 8 / 9 / 10 | Docker 用户空间容器（核心升级 + GUI 依赖） | **否（0 覆盖）** | **否（0 覆盖）** |
| 自托管 `full_rhel`（RHEL 8/9/10） | 需 `workflow_dispatch` + `full_rhel=true` | **按策略不启用** | **按策略不启用** |

因此，`d1ff6b9` 的 `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus` 叠加 `TemporaryFileSystem=/run:ro` 在 **EL 系三个主要 systemd 版本（Rocky 8.10 systemd 239、Rocky 9.9 systemd 252、Rocky 10.3 systemd 257）与 SELinux Enforcing 实机内核策略下目前为 0 覆盖**。必须使用官方 `v0.4.0` 最终安装包在四台一次性虚拟机中补跑并留存独立回执。

---

## 2. 精确资产清单与 `/mnt/isg-v04-rehearsal/` 暂存布局

### 2.1 统一 Linux 虚拟机暂存目录树

遵循 Linux 虚拟机上传路径约定，统一将全部复验输入暂存于 `/mnt/isg-v04-rehearsal/` 下（每台目标机可按需仅同步该平台所需子目录，也可同步完整目录树）：

```text
/mnt/isg-v04-rehearsal/
├── src/                                      # 解压后的官方 isg-0.4.0-src.tar.gz（扁平归档，须带 -C 提取）
├── v0.3.0/                                   # --baseline-dir：官方 v0.3.0 发布资产
│   ├── SHA256SUMS                            # 固定摘要 90c79c03...
│   ├── isg-0.3.0-1.el8.x86_64.rpm            # Rocky 8 / 9 / 10 必需
│   ├── isg-gui-0.3.0-1.el8.x86_64.rpm        # Rocky 8 / 9 / 10 必需
│   ├── isg_0.3.0-1_ubuntu24.04_amd64.deb     # Ubuntu 24.04 必需（必须带发行版后缀）
│   └── isg-gui_0.3.0-1_ubuntu24.04_amd64.deb # Ubuntu 24.04 必需（必须带发行版后缀）
└── v0.4.0/
    ├── release-manifest/
    │   ├── SHA256SUMS                        # 官方 v0.4.0 发布清单（6d84ea3a...）
    │   └── isg-0.4.0-src.tar.gz              # 官方源码归档（9363859c...）
    ├── bundle/                               # --release-dir：五 ELF + BUILD-INFO + 6 行固定顺序 SHA256SUMS
    │   ├── isgd
    │   ├── isgctl
    │   ├── isg-sim
    │   ├── isg-gui
    │   ├── isg-compute-worker
    │   ├── BUILD-INFO
    │   └── SHA256SUMS
    ├── rpm/                                  # --rpm-dir：官方 v0.4.0 EL8 RPM 对
    │   ├── isg-0.4.0-1.el8.x86_64.rpm
    │   └── isg-gui-0.4.0-1.el8.x86_64.rpm
    └── deb/                                  # --deb-dir：官方 v0.4.0 Ubuntu 24.04 DEB 对（勿混放无后缀名或 22.04 包）
        ├── isg_0.4.0-1_ubuntu24.04_amd64.deb
        └── isg-gui_0.4.0-1_ubuntu24.04_amd64.deb
```

> **提示**：执行 `--run` 时建议将 `--work-dir` 保持为 `/var/tmp`（由脚本自动创建 `/var/tmp/isg-v04-<target>-*` 回执目录及 `/var/tmp/isg-v04-bin-<target>-*` 受信任根用户执行目录），验收完成后再把生成的回执目录整包拷贝至 `/mnt/isg-v04-rehearsal/receipts/` 导出归档，避免 `/mnt` 挂载参数影响临时文件权限。

### 2.2 官方 `v0.3.0` 基线资产

从 GitHub Release `https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/download/v0.3.0/` 获取并放入 `/mnt/isg-v04-rehearsal/v0.3.0/`：

- `SHA256SUMS`：自身 SHA-256 必须精确等于 **`90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`**（硬编码于 `d1ff6b9` 原版 `scripts/rehearse-v04.py:18`；`HEAD` 由 [`scripts/rehearse-release.py`](../scripts/rehearse-release.py) 内置基线表托管）。
- Rocky 8/9/10 必需：`isg-0.3.0-1.el8.x86_64.rpm`、`isg-gui-0.3.0-1.el8.x86_64.rpm`。
- Ubuntu 24.04 必需：`isg_0.3.0-1_ubuntu24.04_amd64.deb`、`isg-gui_0.3.0-1_ubuntu24.04_amd64.deb`（`rehearse-v04.py` 强制要求 v0.3.0 基线 DEB 保留 `_ubuntu24.04_` 发行后缀名）。
- **自动客户端提取核验**：`rehearse-v04.py --run` 会自动从已核验的 `v0.3.0` 核心包提取 `usr/bin/isgctl` 作为 `ISG_V03_CTL` 供 `tests/v04_e2e.py` 使用，并强制校验其 SHA-256 等于 **`30cd806af70aff7205fa0d8977c4eb50a93aeb2b394550916a85192cb564866c`**（无需手工提取）。

### 2.3 官方 `v0.4.0` 发布资产精确清单（10 项全量摘要）

从 GitHub Release `https://github.com/SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae/releases/download/v0.4.0/` 获取。全部 10 份发布文件的权威 SHA-256（与正式发布回执 `evidence/release/SHA256SUMS` 及 `verified.json` 一致）如下：

| 文件名 | 精确 SHA-256 | 四机复验用途 |
| --- | --- | --- |
| `SHA256SUMS` | `6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9` | 官方清单自身校验（放入 `v0.4.0/release-manifest/`） |
| `isg-0.4.0-src.tar.gz` | `9363859c30909e95fe008d23adba0683d684754d7462b278a26febab03fbe5cb` | 源码包，`-C` 解压至 `/mnt/isg-v04-rehearsal/src/` |
| `isg-0.4.0-1.el8.x86_64.rpm` | `a623dd40a637d75a1f28b98c5e895a284c1118d08041ad012226ce72aaa8952d` | `rocky8`/`rocky9`/`rocky10` 核心包（`v0.4.0/rpm/`） |
| `isg-gui-0.4.0-1.el8.x86_64.rpm` | `bc450cedea5e3f4372a773ae672ae9f17a63d6840d51261d68e5acefa994eeb4` | `rocky8`/`rocky9`/`rocky10` 桌面包（`v0.4.0/rpm/`） |
| `isg_0.4.0-1_ubuntu24.04_amd64.deb` | `b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e` | `ubuntu24.04` 核心包（`v0.4.0/deb/`，`/usr/lib` 布局） |
| `isg-gui_0.4.0-1_ubuntu24.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | `ubuntu24.04` 桌面包（`v0.4.0/deb/`） |
| `isg_0.4.0-1_ubuntu22.04_amd64.deb` | `20ebead747bbc5f27dddcfcc6e2add798f77a255814c65ee89291bf3e762b3a3` | **严禁放入 `ubuntu24.04` 目录**（Jammy `/lib` 布局；由托管 CI 覆盖） |
| `isg-gui_0.4.0-1_ubuntu22.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | Ubuntu 22.04 桌面包（与 24.04/26.04 字节一致；由托管 CI 覆盖） |
| `isg_0.4.0-1_ubuntu26.04_amd64.deb` | `b98970bced6baa9c4fd884275e8881ac748a9ace008238cff18b95f712637d8e` | Ubuntu 26.04 核心包（与 24.04 字节一致；由托管 CI 覆盖） |
| `isg-gui_0.4.0-1_ubuntu26.04_amd64.deb` | `eab7dac23d55a7e738d006d879b90aa86f3845e5cc256a287b9297d7f7ed75af` | Ubuntu 26.04 桌面包（与 22.04/24.04 字节一致；由托管 CI 覆盖） |

### 2.4 获取 `--release-dir`（五 ELF + `BUILD-INFO` + 6 行固定顺序 `SHA256SUMS`）

GitHub Release 页面**不直接附带**五个裸 ELF、独立 `BUILD-INFO` 与 6 行 `SHA256SUMS`（仅含 9 份发布载荷与 1 份总 `SHA256SUMS`），而 `scripts/rehearse-v04.py` 要求 `--release-dir` 内精确包含按以下顺序排列的 6 行纯 LF `SHA256SUMS` 及对应文件：`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`、`BUILD-INFO`。通过以下两种同源方式之一准备 `/mnt/isg-v04-rehearsal/v0.4.0/bundle/`：

#### 方式 1（首选，产物有效期内）：下载托管 CI `rocky8-release-and-rpm` 产物

标签发布运行 **`51288594215`**（`v0.4.0`，产物 ID `17645325447`，有效期至 `2027-03-23T08:38:17Z`）与主分支运行 **`51285041715`**（`main`，产物 ID `17643088588`，有效期至 `2027-03-23T08:19:01Z`）均保存了 `rocky8-release-and-rpm` 产物（内含 `isg-release.tar.gz`，其中 `release/` 目录即合规的 `--release-dir`），且两者的五个 ELF 已在发布流水线中完成逐字节比对一致。

在已登录 `gh`（具有 `repo` / `actions` 读取权限）的受信任 Linux 主机执行：

```bash
set -euo pipefail
STAGE=/mnt/isg-v04-rehearsal
TMP_ART=$(mktemp -d /var/tmp/isg-ci-art.XXXXXXXX)
trap 'rm -rf -- "$TMP_ART"' EXIT

# 优先使用标签运行 51288594215；若回退则替换为 51285041715
gh run download 51288594215 \
    -R SkyWalkerAMD/Instrumentum-Superfrequentationis-Graphicae \
    -n rocky8-release-and-rpm \
    -D "$TMP_ART"

tar -C "$TMP_ART" -xzf "$TMP_ART/isg-release.tar.gz" release
rm -rf -- "$STAGE/v0.4.0/bundle"
mkdir -p -- "$STAGE/v0.4.0/bundle"
cp -a -- "$TMP_ART/release/." "$STAGE/v0.4.0/bundle/"
(cd "$STAGE/v0.4.0/bundle" && sha256sum --strict --check SHA256SUMS)
```

#### 方式 2（Actions 产物过期或无 GitHub 认证时）：Rocky 8 可复现重建

在原生或容器 Rocky Linux 8 x86_64 构建环境（已启用 `powertools` 并安装 [scripts/README.md](../scripts/README.md) 所列桌面开发包，以及官方 **Rust `1.100.1`** GNU 工具链）中，基于已验算的官方 `isg-0.4.0-src.tar.gz`（`9363859c...`，即 `d1ff6b9`）执行双树可复现构建：

```bash
set -euo pipefail
STAGE=/mnt/isg-v04-rehearsal
# 扁平源码归档必须使用 -C 解压至空目录
mkdir -p -- "$STAGE/src"
tar -C "$STAGE/src" -xzf "$STAGE/v0.4.0/release-manifest/isg-0.4.0-src.tar.gz"

export RUSTUP_TOOLCHAIN=1.100.1
cd "$STAGE/src"
cargo fetch --locked --target x86_64-unknown-linux-gnu
# 输出目录必须位于源码树外
bash scripts/verify-reproducible.sh "$STAGE/v0.4.0/bundle"
(cd "$STAGE/v0.4.0/bundle" && sha256sum --strict --check SHA256SUMS)
```

> **无论采用方式 1 还是方式 2**，`--release-dir` 中的五个 ELF 都必须在后续步骤中与官方发布 RPM/DEB 内的对应成员逐字节一致（`rehearse-v04.py --run` 也会自动核验；下节前置闸门可在进入虚拟机前提前锁定）。

### 2.5 暂存卫生红线与扁平源码包解压

在运行任何校验前，逐条确认以下四项卫生要求：

1. **扁平源码包必须带 `-C` 解压**：`isg-0.4.0-src.tar.gz` 没有顶层包裹目录，直接包含 `.cargo/`、`docs/`、`packaging/`、`scripts/` 等路径。务必先建目标目录再执行：
   ```bash
   umask 022
   mkdir -p /mnt/isg-v04-rehearsal/src
   tar -C /mnt/isg-v04-rehearsal/src -xzf /mnt/isg-v04-rehearsal/v0.4.0/release-manifest/isg-0.4.0-src.tar.gz
   ```
2. **严禁在 `--deb-dir` 中混放后缀名与无后缀名 DEB**：`/mnt/isg-v04-rehearsal/v0.4.0/deb/` 只放官方发布命名的 `isg_0.4.0-1_ubuntu24.04_amd64.deb` 与 `isg-gui_0.4.0-1_ubuntu24.04_amd64.deb`；若同时存在构建名 `isg_0.4.0-1_amd64.deb`，`d1ff6b9` 原版 `rehearse-v04.py:103-105`（`HEAD` 位于 `scripts/rehearse-release.py`）会直接拒绝。
3. **严禁将 Ubuntu 22.04（Jammy）DEB 放入 `ubuntu24.04` 目录**：`isg_0.4.0-1_ubuntu22.04_amd64.deb`（`20ebead7...`）把 systemd 与 udev 单元打包在 `/lib/...` 下，而 Ubuntu 24.04 要求 `/usr/lib/...`（`b98970bc...`），误放会在 `--run` 的 vendor payload 检查中失败。
4. **清理旧 RC 残留**：切勿在 `/mnt/isg-v04-rehearsal/` 复用任何来自 `42792ff` RC 的 RPM、DEB 或源码树。

### 2.6 强制前置 SHA-256 闸门（严防误跑旧 RC `42792ff` 包）

> **关键警告**：`scripts/rehearse-v04.py --preflight` **不会**将暂存的 `v0.4.0` RPM/DEB 与官方发布 `SHA256SUMS` 做哈希比对，也**不会**解包校验 `isg-compute@.service`！由于 `42792ff` 到 `d1ff6b9` 未修改 Rust 源码、仅修改了 `packaging/systemd/isg-compute@.service` 与 `scripts/test-installed-compute.py`，**旧 RC `42792ff` 打包出的 RPM/DEB 可以完全通过 `--preflight`**。因此，在执行 `--preflight` 与 `--run` 之前，**必须**先通过下方强加密闸门。

在已放齐资产的 Linux 主机（或在对应目标 VM 上按该平台包类型）执行：

```bash
bash -euo pipefail <<'GATE'
export LC_ALL=C
STAGE=/mnt/isg-v04-rehearsal
V04_MANIFEST="$STAGE/v0.4.0/release-manifest/SHA256SUMS"
V03_MANIFEST="$STAGE/v0.3.0/SHA256SUMS"

# 1. 锁定官方 v0.4.0 与 v0.3.0 SHA256SUMS 自身摘要
printf '6d84ea3a4d296f01bf4dd14ed1dbb8601594dfae74f2dce75ae9d93e963cb3e9  %s\n' "$V04_MANIFEST" | sha256sum --strict --check
printf '90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0  %s\n' "$V03_MANIFEST" | sha256sum --strict --check

check_in_manifest() {
    local manifest=$1 file=$2 digest name
    digest=$(sha256sum -- "$file" | awk '{print $1}')
    name=$(basename -- "$file")
    grep -Fx -- "${digest}  ${name}" "$manifest" >/dev/null || {
        echo "GATE FAIL: $file ($digest) not matched in $manifest" >&2
        exit 1
    }
    printf 'GATE OK  %s  %s\n' "$digest" "$name"
}

# 2. 校验官方 v0.4.0 源码包
check_in_manifest "$V04_MANIFEST" "$STAGE/v0.4.0/release-manifest/isg-0.4.0-src.tar.gz"
verified_any=0

# 3. 校验已暂存的 v0.4.0 / v0.3.0 RPM（若存在 rpm 目录且本机具备 rpm2cpio）
if [[ -d "$STAGE/v0.4.0/rpm" ]] && command -v rpm2cpio >/dev/null 2>&1; then
    check_in_manifest "$V04_MANIFEST" "$STAGE/v0.4.0/rpm/isg-0.4.0-1.el8.x86_64.rpm"
    check_in_manifest "$V04_MANIFEST" "$STAGE/v0.4.0/rpm/isg-gui-0.4.0-1.el8.x86_64.rpm"
    check_in_manifest "$V03_MANIFEST" "$STAGE/v0.3.0/isg-0.3.0-1.el8.x86_64.rpm"
    check_in_manifest "$V03_MANIFEST" "$STAGE/v0.3.0/isg-gui-0.3.0-1.el8.x86_64.rpm"
    # 直接断言核心 RPM 载荷包含 d1ff6b9 的 InaccessiblePaths 修复并与源码树逐字节一致
    rpm2cpio "$STAGE/v0.4.0/rpm/isg-0.4.0-1.el8.x86_64.rpm" \
        | cpio --quiet -i --to-stdout './usr/lib/systemd/system/isg-compute@.service' \
        | cmp - "$STAGE/src/packaging/systemd/isg-compute@.service"
    grep -Fxq 'InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus' \
        "$STAGE/src/packaging/systemd/isg-compute@.service"
    echo "GATE OK  RPM isg-compute@.service matches d1ff6b9 InaccessiblePaths"
    verified_any=1
fi

# 4. 校验已暂存的 v0.4.0 / v0.3.0 Ubuntu 24.04 DEB（若存在 deb 目录且本机具备 dpkg-deb）
if [[ -d "$STAGE/v0.4.0/deb" ]] && command -v dpkg-deb >/dev/null 2>&1; then
    check_in_manifest "$V04_MANIFEST" "$STAGE/v0.4.0/deb/isg_0.4.0-1_ubuntu24.04_amd64.deb"
    check_in_manifest "$V04_MANIFEST" "$STAGE/v0.4.0/deb/isg-gui_0.4.0-1_ubuntu24.04_amd64.deb"
    check_in_manifest "$V03_MANIFEST" "$STAGE/v0.3.0/isg_0.3.0-1_ubuntu24.04_amd64.deb"
    check_in_manifest "$V03_MANIFEST" "$STAGE/v0.3.0/isg-gui_0.3.0-1_ubuntu24.04_amd64.deb"
    # 严防混放无后缀名或 Jammy 22.04 DEB
    for forbidden in "$STAGE/v0.4.0/deb/isg_0.4.0-1_amd64.deb" \
                     "$STAGE/v0.4.0/deb/isg-gui_0.4.0-1_amd64.deb" \
                     "$STAGE/v0.4.0/deb/"*ubuntu22.04*; do
        if [[ -e "$forbidden" || -L "$forbidden" ]]; then
            echo "GATE FAIL: forbidden file in --deb-dir: $forbidden" >&2
            exit 1
        fi
    done
    # 直接断言核心 DEB 载荷包含 d1ff6b9 的 InaccessiblePaths 修复并与源码树逐字节一致
    dpkg-deb --fsys-tarfile "$STAGE/v0.4.0/deb/isg_0.4.0-1_ubuntu24.04_amd64.deb" \
        | tar -xOf - './usr/lib/systemd/system/isg-compute@.service' \
        | cmp - "$STAGE/src/packaging/systemd/isg-compute@.service"
    grep -Fxq 'InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus' \
        "$STAGE/src/packaging/systemd/isg-compute@.service"
    echo "GATE OK  DEB isg-compute@.service matches d1ff6b9 InaccessiblePaths"
    verified_any=1
fi

if [[ "$verified_any" -eq 0 ]]; then
    echo "GATE FAIL: neither RPM (with rpm2cpio) nor DEB (with dpkg-deb) payload was verified under $STAGE/v0.4.0/" >&2
    exit 1
fi

# 5. 校验 --release-dir 6 行清单顺序与纯 LF 格式
(cd "$STAGE/v0.4.0/bundle" && sha256sum --strict --check SHA256SUMS)
printf 'isgd\nisgctl\nisg-sim\nisg-gui\nisg-compute-worker\nBUILD-INFO\n' \
    | diff -u - <(awk '{print $2}' "$STAGE/v0.4.0/bundle/SHA256SUMS")
echo "ALL PRE-RUN PROVENANCE GATES PASSED"
GATE
```

---

## 3. 离线 OS 依赖总表、一次性 VM 预置与分目标执行步骤

### 3.1 通用一次性 VM 前置条件（所有四台来宾）

> **破坏性警示**：`rehearse-v04.py --run` 会以 `root` 身份在来宾操作系统内执行真实包安装、升级、降级、卸载、启停服务与 SELinux 策略装卸。**只允许在可随时销毁/回滚快照的一次性 x86_64 Linux 虚拟机中执行**，严禁在生产服务器或主力开发机运行。

进入每台干净来宾 VM 后，先核对以下前置条件：

```bash
(
set -euo pipefail

# 1. 必须为完整 x86_64 虚拟机且 PID 1 为 booted systemd（非容器、非 chroot）
uname -m | grep -Fx x86_64 || { echo "FAIL: arch is not x86_64" >&2; exit 1; }
systemd-detect-virt --quiet --vm || { echo "FAIL: not a full VM" >&2; exit 1; }
echo "OK: full VM"
! systemd-detect-virt --quiet --container || { echo "FAIL: running inside container" >&2; exit 1; }
echo "OK: not container"
test "$(cat /proc/1/comm)" = "systemd" || { echo "FAIL: PID 1 is not systemd" >&2; exit 1; }
echo "OK: PID 1 systemd"

# 2. 确认零 ISG 历史包与文件残留
for p in /usr/sbin/isgd /usr/bin/isgctl /usr/bin/isg-sim \
         /usr/bin/isg-gui /usr/libexec/isg/isg-compute-worker \
         /usr/libexec/isg/plugins/isgctl /run/isg-compute/worker.sock; do
    [[ ! -e "$p" && ! -L "$p" ]] || { echo "FAIL: residual ISG path exists: $p" >&2; exit 1; }
done
for d in /var/lib/isg /var/lib/isg-sim; do
    if [[ -e "$d" || -L "$d" ]]; then
        [[ -d "$d" && ! -L "$d" ]] && test -z "$(find "$d" -mindepth 1 -maxdepth 1 -print -quit)" \
            || { echo "FAIL: non-empty or invalid residual state path: $d" >&2; exit 1; }
    fi
done
for prefix in /etc/systemd/system /run/systemd/system; do
    for u in isgd.service isg-sim.service isg-compute.socket isg-compute@.service; do
        [[ ! -e "$prefix/$u" && ! -L "$prefix/$u" && ! -e "$prefix/$u.d" && ! -L "$prefix/$u.d" ]] \
            || { echo "FAIL: residual systemd unit or drop-in exists: $prefix/$u" >&2; exit 1; }
    done
done
echo "OK: VM preconditions passed"
)
```

### 3.2 经源码核实的离线 OS 依赖总表（`ISG_PACKAGE_OFFLINE=1`）

`rehearse-v04.py --run` 在调用 `scripts/test-package.sh` 时强制注入 `ISG_PACKAGE_OFFLINE=1`（Rocky 上使用 `dnf --disablerepo=*`，Ubuntu 上使用 `dpkg -i` + `apt-get check` + `apt-get --no-download purge`），且**始终同时安装 `isg` 与 `isg-gui`**（含 `v0.3.0` 与 `v0.4.0` 两个版本）。因此，**即使不启用桌面图形冒烟测试，所有 `isg-gui` 运行时共享库依赖也必须提前预装完毕**，否则离线事务会因缺依赖立即中止。

下表对照 `isg-0.4.0-src.tar.gz` 全部调用链核实：

| 依赖类别 | Rocky 8.10 / 9.9 / 10.3（RPM，`--enforcing`） | Ubuntu 24.04（DEB，`--systemd`） | 核实调用位置 |
| --- | --- | --- | --- |
| **`isg` 核心运行时依赖** | `systemd`、`systemd-udev`、`policycoreutils`（`semodule`/`load_policy`/`restorecon`）、`libselinux-utils`（`getenforce`/`selinuxenabled`/`matchpathcon`）、`libselinux`（`libselinux.so.1`）、`selinux-policy-targeted`、`shadow-utils`（`useradd`/`userdel`/`groupadd`/`groupdel`/`passwd`）、`glibc-common`（`getent`/`getconf`）、`coreutils`（`install`/`stat`/`sha256sum`/`realpath`/`mktemp`/`stdbuf`/`timeout`） | `libc6 (>= 2.28)`、`libgcc-s1`、`passwd`、`init-system-helpers (>= 1.56)`（`deb-systemd-helper`/`deb-systemd-invoke`）、`systemd`、`udev`、`coreutils`、`libc-bin` | [`packaging/rpm/isg.spec`](../packaging/rpm/isg.spec)（62–66）、[`packaging/deb/build.sh`](../packaging/deb/build.sh)（87）、[`scripts/test-package.sh`](../scripts/test-package.sh)、[`scripts/test-package-audit.py`](../scripts/test-package-audit.py)（57）、[`packaging/selinux/check-provider-policy.py`](../packaging/selinux/check-provider-policy.py)（17） |
| **`isg-gui` 运行时依赖（离线模式必装，即使关闭 GUI 冒烟！）** | `hicolor-icon-theme`、`libglvnd-egl`（`libEGL.so.1`）、`libglvnd-glx`（`libGL.so.1`）、`libwayland-client`、`libwayland-egl`、`libX11`、`libX11-xcb`、`libxcb`、`libXcursor`、`libXi`、`libxkbcommon`、`libxkbcommon-x11` | `hicolor-icon-theme`、`libegl1`、`libgl1`、`libwayland-client0`、`libwayland-egl1`、`libx11-6`、`libx11-xcb1`、`libxcb1`、`libxcursor1`、`libxi6`、`libxkbcommon0`、`libxkbcommon-x11-0` | [`packaging/rpm/isg.spec`](../packaging/rpm/isg.spec)（81–88）、[`packaging/deb/build.sh`](../packaging/deb/build.sh)（103）、[`scripts/check-package-split.py`](../scripts/check-package-split.py)（89–100）、[`scripts/test-package.sh`](../scripts/test-package.sh)（200–206, 529–531） |
| **强制预演与测试框架工具** | `python3`（`/usr/bin/python3`；Rocky 8 须装 `python3`/`python36`，不可仅有 `platform-python`）、`binutils`（`readelf`）、`diffutils`（`diff`/`cmp`）、`findutils`（`find`/`xargs`）、`util-linux`（`runuser`）、`cpio`（`cpio`；`rpm2cpio` 由 `rpm` 提供）、`rpm`、`dnf`、`bash`、`gawk`、`grep`、**`audit`**（`auditd.service`/`auditctl`/`ausearch`）、**`dbus-daemon`**（**Rocky 9/10 关键必填**：尽管系统总线仍由默认 `dbus-broker` 托管，但 `tests/systemd_e2e.py:44` 显式拉起私有 `dbus-daemon`！）、**`python3-dbus`**、**`python3-gobject-base`**（`gi.repository.GLib`）；**仅 Rocky 8 关键必填：`dbus-tools`**（提供 `/usr/bin/dbus-monitor`，供仅在 Rocky 8 运行的 `tests/installed_provider_stop.py:76` 使用！） | `python3`（`/usr/bin/python3`）、`binutils`（`readelf`）、`diffutils`（`diff`/`cmp`）、`findutils`（`find`/`xargs`）、`util-linux`（`runuser`）、`dpkg`（`dpkg`/`dpkg-deb`/`dpkg-query`）、`apt`、`tar`、`bash`、`mawk`（或 `gawk`）、`grep`、**`dbus-daemon`**、**`python3-dbus`**、**`python3-gi`** | [`scripts/rehearse-v04.py`](../scripts/rehearse-v04.py)（167–196）、[`scripts/check-elf.sh`](../scripts/check-elf.sh)（22）、[`scripts/inspect-elf.py`](../scripts/inspect-elf.py)（136）、[`scripts/test-package.sh`](../scripts/test-package.sh)（83–97, 491）、[`tests/run-systemd-e2e.sh`](../tests/run-systemd-e2e.sh)（5）、[`tests/systemd_e2e.py`](../tests/systemd_e2e.py)（12, 44）、[`tests/private_logind.py`](../tests/private_logind.py)（6–9）、[`tests/installed_provider_stop.py`](../tests/installed_provider_stop.py)（76, 90）、[`.github/workflows/linux.yml`](../.github/workflows/linux.yml)（315, 369） |
| **可选：桌面图形冒烟（仅当设置 `ISG_PACKAGE_GUI_DISPLAY` / `ISG_SELINUX_GUI_DISPLAY`）** | 公共：`mesa-dri-drivers`、`mesa-libEGL`、`mesa-libGL`。`x11`（仅 Rocky 8/9，EL10 已移除 Xvfb）：`xorg-x11-server-Xvfb`（`xvfb-run`）、`xorg-x11-xauth`。`wayland`（Rocky 10 或 9）：`mutter`、`dbus-tools`（`dbus-run-session`） | 公共：`libgl1-mesa-dri`、`libegl-mesa0`、`libglx-mesa0`。`x11`：`xvfb`、`xauth`。`wayland`：`mutter`、`dbus-daemon`（`dbus-run-session`） | [`scripts/test-installed-gui.sh`](../scripts/test-installed-gui.sh)（31–33）、[`packaging/selinux/check-client.sh`](../packaging/selinux/check-client.sh)（72–84）、[`scripts/README.md`](../scripts/README.md)（147）、[`.github/workflows/linux.yml`](../.github/workflows/linux.yml)（369–376） |
| **可选：独立软件 Vulkan 自检（`--self-check-vulkan-software`，非 root，位于 `rehearse-v04.py` 之外）** | `vulkan-loader`、`mesa-vulkan-drivers`（Rocky 8.10 需附加 `RH_SW_VULKAN=1 VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json`） | `libvulkan1`、`mesa-vulkan-drivers` | [`docs/V04-PACKAGING.md`](V04-PACKAGING.md)（25–34）、[`.github/workflows/linux.yml`](../.github/workflows/linux.yml)（224, 239） |
| **明确无需安装（`rehearse-v04.py --run` 不调用）** | `rpm-build`（`rpm2cpio` 已在 `rpm` 包内）、`checkpolicy`、`setools-console`、`python3-setools`、`policycoreutils-python-utils`、`policycoreutils-devel` — `test-package.sh:566` 调用 `check-compute-policy.py` 时**不传 `--policy`**，直接通过 `ctypes` 调用活体 `libselinux.so.1` 与 `matchpathcon`，不导入 `setools` 也不调用 `checkpolicy` | `auditd`（除非启用第 4.4 节可选外层封装）、SELinux 工具、`dpkg-dev` | [`scripts/test-package.sh`](../scripts/test-package.sh)（566）、[`packaging/selinux/check-compute-policy.py`](../packaging/selinux/check-compute-policy.py)（107–147, 262–274） |

### 3.3 一次性虚拟机离线预装命令（联网预装后务必重启再拍快照）

在联网状态下执行以下预装命令，完成后**重启一次来宾虚拟机**、核对系统干净度并打离线基线快照，再断网（或离线）执行 `--run`。

#### Rocky Linux 8.10 预装命令（root）

```bash
# 1. 预装核心/GUI 离线依赖 + 测试工具（含 Rocky 8 专有必装 dbus-tools 与 dbus-daemon）
dnf -y install \
    python3 binutils diffutils findutils util-linux cpio \
    audit policycoreutils libselinux-utils selinux-policy-targeted \
    shadow-utils glibc-common \
    dbus-daemon dbus-tools python3-dbus python3-gobject-base \
    hicolor-icon-theme libglvnd-egl libglvnd-glx \
    libwayland-client libwayland-egl \
    libX11 libX11-xcb libxcb libXcursor libXi libxkbcommon libxkbcommon-x11

# 2. 启用 auditd 并重启虚拟机（确保 dbus-daemon 与内核/策略处于一致运行态）
systemctl enable --now auditd.service
reboot
```

> **Rocky 8.10 专有重启红线**：若 `dnf install` 过程更新了 `dbus-daemon` 软件包，正在运行的 `dbus.service` 的 `/proc/<MainPID>/exe` 会指向已删除的旧文件（`(deleted)`），导致 `test-package-audit.py --snapshot-rocky8-dbus` 的 `os.path.samefile` 校验失败。**在 Rocky 8.10 完成依赖安装后务必重启一次虚拟机**，重启后再执行以下核对：
> ```bash
> (
> set -euo pipefail
> ! rpm -q isg >/dev/null 2>&1 && ! rpm -q isg-gui >/dev/null 2>&1 \
>     || { echo "FAIL: residual isg or isg-gui RPM installed" >&2; exit 1; }
> test "$(getenforce)" = "Enforcing" || { echo "FAIL: SELinux is not Enforcing" >&2; exit 1; }
> systemctl is-active --quiet auditd.service || { echo "FAIL: auditd.service is not active" >&2; exit 1; }
> auditctl -s | awk '$1 == "enabled" && ($2 == 1 || $2 == 2) {ok=1} $1 == "lost" && $2 == 0 {zero=1} END {exit !(ok && zero)}' \
>     || { echo "FAIL: kernel auditing disabled or lost != 0" >&2; exit 1; }
> sudo python3 -B /mnt/isg-v04-rehearsal/src/scripts/test-package-audit.py --snapshot-rocky8-dbus
> )
> ```
> 确认输出完整 `isg_rocky8_distribution_dbus_identity` JSON 且退出码为 `0` 后，再拍干净快照并开始复验。

#### Rocky Linux 9.9 / 10.3 预装命令（root）

```bash
# 1. 预装核心/GUI 离线依赖 + 测试工具
# 注意：必须安装 dbus-daemon 包以提供 tests/systemd_e2e.py 所需的私有 /usr/bin/dbus-daemon；
# 同时保持系统总线默认 dbus-broker.service 不变（勿切换或禁用 dbus-broker）。
# 若需追加 Wayland 桌面图形冒烟，再额外安装 dbus-tools、mutter、mesa-dri-drivers 等包。
dnf -y install \
    python3 binutils diffutils findutils util-linux cpio \
    audit policycoreutils libselinux-utils selinux-policy-targeted \
    shadow-utils glibc-common \
    dbus-daemon python3-dbus python3-gobject-base \
    hicolor-icon-theme libglvnd-egl libglvnd-glx \
    libwayland-client libwayland-egl \
    libX11 libX11-xcb libxcb libXcursor libXi libxkbcommon libxkbcommon-x11

systemctl enable --now auditd.service
reboot
```

重启后核对：

```bash
(
set -euo pipefail
! rpm -q isg >/dev/null 2>&1 && ! rpm -q isg-gui >/dev/null 2>&1 \
    || { echo "FAIL: residual isg or isg-gui RPM installed" >&2; exit 1; }
test "$(getenforce)" = "Enforcing" || { echo "FAIL: SELinux is not Enforcing" >&2; exit 1; }
test "$(systemctl show -p Id --value dbus.service)" = "dbus-broker.service" \
    || { echo "FAIL: system dbus.service is not dbus-broker.service" >&2; exit 1; }
command -v dbus-daemon >/dev/null || { echo "FAIL: dbus-daemon binary missing" >&2; exit 1; }
systemctl is-active --quiet auditd.service || { echo "FAIL: auditd.service is not active" >&2; exit 1; }
auditctl -s | awk '$1 == "enabled" && ($2 == 1 || $2 == 2) {ok=1} $1 == "lost" && $2 == 0 {zero=1} END {exit !(ok && zero)}' \
    || { echo "FAIL: kernel auditing disabled or lost != 0" >&2; exit 1; }
echo "OK: Rocky 9/10 preconditions passed"
)
```

#### Ubuntu 24.04 预装命令（root）

```bash
apt-get update
apt-get -y install \
    python3 binutils diffutils findutils util-linux \
    dbus-daemon python3-dbus python3-gi \
    udev systemd passwd init-system-helpers \
    hicolor-icon-theme libegl1 libgl1 \
    libwayland-client0 libwayland-egl1 \
    libx11-6 libx11-xcb1 libxcb1 libxcursor1 libxi6 \
    libxkbcommon0 libxkbcommon-x11-0

# 可选：若需与历史 matrix-summary.json 保持外层 auditd 同口径记录，额外安装并启用 auditd
# apt-get -y install auditd && systemctl enable --now auditd.service

# 确认无 ISG 包及 rc 配置残留，随后重启并拍基线快照
! dpkg-query -W -f='${Package}\n' 2>/dev/null | grep -Ex 'isg|isg-gui'
```

### 3.4 `scripts/rehearse-v04.py` CLI 参数、返回码与跨平台预检说明

#### 精确 CLI 参数（`d1ff6b9` 原版 `rehearse-v04.py:268-291`；`HEAD` 已封装至 `scripts/rehearse-release.py`）

- **互斥模式开关**（同时传入任意两个将直接返回退出码 `2`）：
  - `--plan`（*未传模式参数时的默认模式*）：打印按目标生成的 Linux 来宾执行命令；零文件系统读写。
  - `--preflight`：跨平台只读预检已暂存文件；不依赖原生 RPM/DEB/Linux 工具或虚拟机。
  - `--run`：在一台干净的 x86_64 Linux 虚拟机内执行破坏性离线全量复验（对 `/run/isg-v04-rehearsal.lock` 加独占非阻塞 `flock`）。
- **目标选择与路径参数**：
  - `--target {rocky8,rocky9,rocky10,ubuntu24.04}`（`action="append"`）：省略时 `--plan`/`--preflight` 遍历全部 4 个目标；**传入多于一个 `--target` 会被拒绝**（退出码 `2`，提示 `select only one --target`）；`--run` **强制要求且仅允许传入一个** `--target`。
  - `--release-dir`（默认 `/staging/v0.4.0/bundle`）：五 ELF `v0.4.0` 发布目录（`isgd`、`isgctl`、`isg-sim`、`isg-gui`、`isg-compute-worker`、`BUILD-INFO`、`SHA256SUMS`），取自 `rocky8-release-and-rpm` 产物或 Rocky 8 可复现构建（见第 2.4 节）。
  - `--rpm-dir`（默认 `/staging/v0.4.0/rpm`）：正式 `v0.4.0` EL8 RPM 对（`isg-0.4.0-1.el8.x86_64.rpm`、`isg-gui-0.4.0-1.el8.x86_64.rpm`）。
  - `--deb-dir`（默认 `/staging/v0.4.0/deb`）：正式 `v0.4.0` Noble DEB 对，接受带发行后缀名 `isg{,-gui}_0.4.0-1_ubuntu24.04_amd64.deb` 或无后缀构建名 `isg{,-gui}_0.4.0-1_amd64.deb` 二者之一（**若两套同时存在直接报错**）。
  - `--baseline-dir`（默认 `/staging/v0.3.0`）：官方 `v0.3.0` `SHA256SUMS`（固定校验 `90c79c03d5a743181828b6ae36e4e97e34bf2ac6b40a7dc5972a962035d057c0`）及对应平台基线包。
  - `--work-dir`（默认 `/var/tmp`）：已存在的父目录，脚本在其中创建 `isg-v04-<target>-XXXXXXXX/`（存放 `v04-e2e.log`、`package-roundtrip.log`，Rocky 上另含 `isg-package-audit.XXXXXXXX/`）。

#### 精确返回码

| 退出码 | 触发场景 |
| --- | --- |
| **`0`** | `--help`、`--plan`、通过的 `--preflight`，或全量通过的 `--run`。 |
| **`2`** | `argparse` 参数错误（未知选项、非法 `--target`、混用互斥模式开关、传入超过 1 个 `--target`，或 `--run` 缺少 `--target`）。 |
| **`1`** | 捕获 `(ValueError, OSError, subprocess.CalledProcessError)`（`d1ff6b9` 第 317–318 行），向 stderr 输出 `v0.4 rehearsal: <原因>`（缺文件/符号链接、摘要/魔数/ELF/载荷不匹配、来宾 OS/虚拟化/root/SELinux/干净度未通过、`/run/isg-v04-rehearsal.lock` 并发冲突，或子脚本失败）。 |

#### 跨平台（含 Windows Python 3.x）预检兼容性与校验边界

- **`--plan`（完全兼容，退出码 `0`）**：仅使用纯标准库（`argparse`、`shlex.quote`、`print`），零文件系统与 POSIX 调用；如需生成直接复制到 Linux VM 的命令，请显式传入 `/mnt/isg-v04-rehearsal/...` 形式的 Linux 路径。
- **`--preflight`（在 Windows / 非 Linux Python 3.x 上直接可用，退出码 `0`）**：所有 POSIX 专属导入与调用（`fcntl`、`os.O_NOFOLLOW`、`os.geteuid()`、`/etc/os-release`、`/proc/1/comm`、`systemd-detect-virt`、`getenforce`）均严格位于 `if args.run:` 分支内，`--preflight` 仅调用跨平台 `Path.lstat`、`stat.S_ISREG`、`Path.read_bytes`、`os.path.lexists`、`hashlib.sha256`。在非 Linux 主机预检本地暂存目录时须注意：
  1. 显式传入 `--release-dir`、`--baseline-dir`、`--rpm-dir`、`--deb-dir` 覆盖默认 `/staging/...` 路径；
  2. 两份 `SHA256SUMS`（`v0.3.0` 与 `v0.4.0/bundle`）必须保持**纯 LF（`\n`）**字节，CRLF 会同时破坏固定 `BASELINE_SHA256` 与 `verify_release()`（`d1ff6b9` 第 86 行）的 `"{}  {}\n"` 逐字节比对；
  3. 每个暂存文件必须是**常规文件**（不可为符号链接，`regular()` 使用 `lstat` + `S_ISREG` 校验）；
  4. **`--preflight` 校验边界**：仅校验 `v0.3.0` 清单与基线包 SHA-256、`v0.4.0` 6 行 `bundle/SHA256SUMS` + 5 个 x86-64 ELF 文件头 + `BUILD-INFO` 摘要、以及暂存的 `v0.4.0` RPM/DEB 文件魔数并打印其 SHA-256；**不会**检查 `BUILD-INFO` 内容、`check-elf.sh` ABI/GLIBC、`check-package-split.py`、包内载荷（含 `isg-compute@.service`）、`v0.3.0` `isgctl`（`30cd806a...`）或 Noble `/usr/lib/` 路径（这些检查仅在 Linux VM 的 `--run` 及第 2.6 节前置闸门中完成；在 `HEAD` 上进行 `v0.5.0` 预发布预检时，可使用 [`scripts/rehearse-release.py`](../scripts/rehearse-release.py) 及可选 `--candidate-sha256`）。
- **`--run` 在非 x86_64 Linux 主机上安全拦截（退出码 `1`）**：`guest_version()`（`d1ff6b9` 第 147–148 行）在调用 `os.geteuid()` 或 `fcntl` 之前即退出并报错 `v0.4 rehearsal: native execution requires an x86_64 Linux guest`。

### 3.5 四台虚拟机三段式执行命令（`--plan` -> `--preflight` -> root `--run`）

在 `/mnt/isg-v04-rehearsal/src` 目录下，对每台虚拟机依次执行 `--plan`、`--preflight`（普通用户即可）与 `--run`（一次性 VM 内 root）。以下按四个目标分别给出完整命令。

#### 目标 A：`rocky8`（Rocky Linux 8.10 · RPM · `--enforcing`）

```bash
cd /mnt/isg-v04-rehearsal/src

# 1. 查看计划命令（只读）
python3 -B scripts/rehearse-v04.py --plan --target rocky8 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp

# 2. 离线预检（须先通过第 2.6 节官方 SHA256SUMS 闸门）
python3 -B scripts/rehearse-v04.py --preflight --target rocky8 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm

# 3. 一次性 Rocky 8.10 Enforcing VM 内以 root 执行完整复验
sudo python3 -B scripts/rehearse-v04.py --run --target rocky8 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp
```

#### 目标 B：`rocky9`（Rocky Linux 9.9 · RPM · `--enforcing`）

```bash
cd /mnt/isg-v04-rehearsal/src

python3 -B scripts/rehearse-v04.py --plan --target rocky9 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp

python3 -B scripts/rehearse-v04.py --preflight --target rocky9 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm

sudo python3 -B scripts/rehearse-v04.py --run --target rocky9 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp
```

#### 目标 C：`rocky10`（Rocky Linux 10.3 · RPM · `--enforcing`）

```bash
cd /mnt/isg-v04-rehearsal/src

python3 -B scripts/rehearse-v04.py --plan --target rocky10 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp

python3 -B scripts/rehearse-v04.py --preflight --target rocky10 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm

sudo python3 -B scripts/rehearse-v04.py --run --target rocky10 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --rpm-dir /mnt/isg-v04-rehearsal/v0.4.0/rpm \
    --work-dir /var/tmp
```

#### 目标 D：`ubuntu24.04`（Ubuntu 24.04 · DEB · `--systemd`）

```bash
cd /mnt/isg-v04-rehearsal/src

python3 -B scripts/rehearse-v04.py --plan --target ubuntu24.04 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --deb-dir /mnt/isg-v04-rehearsal/v0.4.0/deb \
    --work-dir /var/tmp

python3 -B scripts/rehearse-v04.py --preflight --target ubuntu24.04 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --deb-dir /mnt/isg-v04-rehearsal/v0.4.0/deb

sudo python3 -B scripts/rehearse-v04.py --run --target ubuntu24.04 \
    --release-dir /mnt/isg-v04-rehearsal/v0.4.0/bundle \
    --baseline-dir /mnt/isg-v04-rehearsal/v0.3.0 \
    --deb-dir /mnt/isg-v04-rehearsal/v0.4.0/deb \
    --work-dir /var/tmp
```

每个 `--run` 内部会自动按序执行：`check-elf.sh` -> `check-package-split.py` -> 暂存的 `v0.4.0` 安装包与 `--release-dir` 五 ELF 逐字节比对（DEB 额外校验 `/usr/lib/` 下的 `isg-compute.socket` 与 `70-isg.rules`）-> 从已核验 `v0.3.0` 核心包提取 `isgctl`（校验 `30cd806a...`）-> 运行 `tests/v04_e2e.py`（日志写入 `v04-e2e.log`）-> 运行 `ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh`（日志写入 `package-roundtrip.log`，Enforcing 审计原文及 JSON 回执写入同目录下的 `isg-package-audit.*/`）。

---

## 4. 严格审计与功能验收判据

本节完全对齐 `scripts/test-package-audit.py`、`scripts/test-package.sh`、`scripts/test-installed-compute.py` 与 `packaging/selinux/` 的机器校验逻辑；任何一项不满足均判该目标**未通过**，不得手工豁免或降级放行。

### 4.1 Rocky 8.10 / 9.9 / 10.3（SELinux Enforcing）共性硬判据

1. **包生命周期与套件全通过**：
   - `rehearse-v04.py --run` 进程退出码为 `0`；在原版 `v0.4.0`（`d1ff6b9`）源码包下每台共计 **26/26** 项通过（`v04_e2e.py` 5 项 + `run-e2e.sh` 18 项 + `run-installed-unit-e2e.sh` 1 项 + `run-systemd-e2e.sh` 2 项；注：`v0.5.0` 预发布分支已扩充 `tests/v04_e2e.py` 用例，详见 [0.5 预发布说明](V05-PRERELEASE-NOTES.md) 与 [测试说明](../tests/README.md)）。
   - 完成 `v0.3.0 -> v0.4.0 -> v0.3.0` 往返（保留既有配置、模拟状态、`isg-admin` GID，降级后清除 v0.4 计算单元与工作进程）、`v0.3.0` 卸载、全新 `v0.4.0` 核心包安装（`isg-compute` UID/GID 跨重装保持不变）与运行态卸载（原始 `isgd`/`isg-sim` 进程终止，公共/私有套接字与单元注册清零，`semodule -s targeted -lfull` 中无 `isg` 模块残留）。
2. **零拒绝与零审计丢失**：
   - 全部审计窗口（含完整生命周期 `lifecycle.json` 及全部运行期窗口 JSON）必须满足：`denied == 0`、`lost_start == 0`、`lost_end == 0`（即 `lost == [0, 0]`）、`raw_avc == 0`、`errors == []`、`unexpected_records == []`。
3. **SELinux 文件、套接字与进程标签核验**（对照 [`packaging/selinux/isg.fc`](../packaging/selinux/isg.fc)、[`check-client.sh`](../packaging/selinux/check-client.sh) 与 [`check-compute-policy.py`](../packaging/selinux/check-compute-policy.py)）：

   | 对象类别 | 路径 / 单元 | 要求 SELinux 类型（及关键权限） |
   | --- | --- | --- |
   | systemd 单元文件 | `/usr/lib/systemd/system/isgd.service` | `isgd_unit_t`（`matchpathcon -V` 通过） |
   | systemd 单元文件 | `/usr/lib/systemd/system/isg-compute@.service` | `isg_compute_unit_t` |
   | 可执行文件 | `/usr/sbin/isgd` | `isgd_exec_t` |
   | 可执行文件 | `/usr/bin/isg-sim` | `isg_sim_exec_t` |
   | 可执行文件 | `/usr/libexec/isg/isg-compute-worker` | `isg_compute_exec_t`（`0755 root:root`） |
   | 可执行文件 | `/usr/libexec/isg/plugins/isgctl` | `isg_plugin_exec_t`（独立 inode，`0755 root:root`） |
   | 可执行文件 | `/usr/bin/isgctl`、`/usr/bin/isg-gui` | `bin_t` |
   | 运行时目录与套接字 | `/run/isg`、`/run/isg/isgd.sock` | `isgd_runtime_t`、`isgd_socket_t` |
   | 运行时套接字 | `/run/isg-sim/device.sock` | `isg_sim_runtime_t` |
   | 私有计算端点 | `/run/isg-compute`、`/run/isg-compute/worker.sock` | `isg_compute_runtime_t`（`0700 root:root`）、`isg_compute_socket_t`（`0600 root:root`） |
   | 活跃进程域 | `isgd.service`、`isg-sim.service`、`isg-compute@*.service` | `isgd_t`、`isg_sim_t`、`isg_compute_t`（均 `NoNewPrivs=1`、`Seccomp=2`、`CapBnd=0`） |

4. **`d1ff6b9` 修复专项验收（systemd 239 / 252 / 257）**：
   - `d1ff6b9` `test-package.sh:461` 确认已安装单元文件与 `packaging/systemd/isg-compute@.service`（含 `InaccessiblePaths=-/run/isg -/run/isg-compute -/run/isg-sim -/run/dbus`）逐字节一致。
   - `scripts/test-installed-compute.py` 在 systemd 239（Rocky 8.10）、252（Rocky 9.9）、257（Rocky 10.3）与 Enforcing 下通过，并打印完整 JSON：确认普通账户 `nobody` 连接 `/run/isg-compute/worker.sock` 返回 `EACCES`；工作进程私有挂载命名空间中 `dev/nvidiactl`、`dev/kfd`、`dev/mem`、`dev/port`、`run/isg/isgd.sock`、`run/isg-compute/worker.sock`、`run/isg-sim/device.sock`、`run/dbus/system_bus_socket` 八条路径的 `lstat()` **全部抛出 `FileNotFoundError`**；断开连接后工作进程与激活实例干净退出，原 `isgd.service` `MainPID` 未重启且 `/proc/<pid>/maps` 中未加载 `libvulkan*.so`。
   - `packaging/selinux/check-compute-policy.py` 与 `check-provider-policy.py` 在 Enforcing 活体内核下通过。

### 4.2 仅 Rocky 8.10（`rocky8`）专有审计判据

1. **全部四个固定策略运行期窗口必须全零**：
   - `managed.json`、`restart.json`、`steady.json`、`held.json` 四个运行期窗口均必须满足：`raw_avc == 0`、**`raw_user_avc == 0`**、`denied == 0`、`lost_start == 0`、`lost_end == 0`、`policy_load_serials == []`、`policyload_sequence_start == policyload_sequence_end`。
   - 外层 `managed.json` 必须记录严格嵌套有序的 6 个子窗口标记序号：`restart-begin < steady-begin < steady-end < held-begin < held-end < restart-end`。
   - `held.json` 必须校验通过显式 `StopUnit` 停机证据六件套（`runtime-inputs.json`、`runtime-sample.json`、`stop-bus-methods.log`、`stop-observer-peers.json`、`stop-job-bus.log`、`stop-job.json`），证明被停机的 `isg-plugin-labpsu.service` 与活跃 `isgd.service` 的可执行文件与官方发布 ELF SHA-256 一致，且最终状态为 `ActiveState=inactive`、`MainPID=0`、`Result=success`。
2. **完整生命周期 `dbus-daemon` 策略重载通知 1-对-1 强关联（严禁按数量或关键词豁免）**：
   - 仅 Rocky 8 的**完整生命周期窗口**（`lifecycle.json`）允许系统 `dbus-daemon` 在内核策略重载后异步发出的 `USER_AVC` 策略通知（`avc:  received policyload notice (seqno=N)`）。
   - **必须归档每一条 `USER_AVC` 原始审计行**（`policyload_notices[*].raw` 及 `lifecycle.audit` 原文），并由 `test-package-audit.py` 逐条证实以下全部条件：
     - 发送进程身份精确匹配快照 `rocky8-dbus-identity.json`（`pid == MainPID`、`uid == sauid == dbus UID`、`exe="/usr/bin/dbus-daemon"`、`subj=system_u:system_r:system_dbusd_t:s0...`、`auid=4294967295`、`ses=4294967295`），且生命周期结束时再次核验 `dbus_identity()` 未发生任何变化（`pid`、`start_ticks`、`sha256`、`samefile` 完全一致）。
     - 每一条通知按**时间戳（`notice.timestamp >= load.timestamp`）、审计序号（`notice.serial > load.serial`）以及严格单调递增的内核策略代次 `seqno`**，与一次合法包/策略事务（`baseline-install`、`candidate-upgrade`、`baseline-downgrade`、`baseline-erase`、`candidate-fresh-install`、`candidate-erase`）内的 `MAC_POLICY_LOAD` + `SYSCALL`（`/usr/sbin/load_policy`、`uid=0`、匹配 `auid`/`ses`）+ `SOFTWARE_UPDATE`（`comm=dnf`、`sw_type=rpm`、`res=success`、对应 `isg-0.3.0`/`isg-0.4.0`）建立 **1-对-1** 精确映射。
     - `missing_notice_seqnos == []`、`other_avc_or_user_avc == 0`、`matched_notice_count == kernel_load_count`。
     - 说明：历史 RC 曾观测到 6 条（`seqno=2..7`），正式版以实际事务序列逐条核验为准，**绝不使用固定条数阈值或关键字过滤做宽泛放行**。
3. **`dbus-daemon` 升级后的 `samefile` 故障处置规程**：
   - 若因系统依赖更新替换了 `dbus-daemon` RPM 且未重启，导致运行中进程指向旧文件而触发 `dbus_identity()` 失败，**必须保留原始失败日志作为故障证据**，先重启 Rocky 8.10 虚拟机、重新确认 `dbus-daemon` 身份核验通过（`samefile` 与 RPM 摘要匹配）且 `auditctl -s` `lost=0`，再在干净快照上重跑。

### 4.3 Rocky 9.9 与 Rocky 10.3（`rocky9` / `rocky10`）专有判据

- 运行期窗口为 `restart.json` 与 `steady.json`（均须 `raw_avc == 0`、`raw_user_avc == 0`、`denied == 0`、`lost_start == 0`、`lost_end == 0`）。
- 由于 Rocky 9/10 使用 `dbus-broker` 托管系统总线而非 EL8 `dbus-daemon`，**完整生命周期窗口（`lifecycle.json`）无任何 `USER_AVC` 豁免**：必须同时满足 `raw_avc == 0`、**`raw_user_avc == 0`**、`denied == 0`、**`policyload_notices == []`**、`lost_start == 0`、`lost_end == 0`（汇总写入 `matrix-summary-*.json` 时对应 `outer_avc=0`、`outer_user_avc=0`、`policy_notices=[]`、`lost=[0, 0]`）。

### 4.4 Ubuntu 24.04（`ubuntu24.04`）判据、外层 `auditd` 封装与 22.04/26.04 覆盖边界

1. **脚本内置行为说明**：`d1ff6b9` 原版 `scripts/rehearse-v04.py:30-31`（`HEAD` 位于 `scripts/rehearse-release.py`）对 `ubuntu24.04` 固定向 `scripts/test-package.sh` 传入 `--systemd`（而非 `--enforcing`），因此脚本内部**不会**调用 `auditctl`/`ausearch` 或输出 `lifecycle.json`。
2. **核心必过判据**：
   - 26/26 项全过（`v04=5` + `process=18` + `installed-unit=1` + `systemd=2`），完成 `v0.3.0 -> v0.4.0 -> v0.3.0` 往返、全新核心安装（`isg-compute` UID/GID 稳定）与运行态 `apt-get purge` 彻底清理（`dpkg-query` 无 `isg`/`isg-gui` 记录及 `rc` 残留）。
   - `scripts/test-installed-compute.py` 在 Ubuntu 24.04 systemd（255）上通过，证实 `d1ff6b9` 的 `InaccessiblePaths` 使全部 8 条屏蔽路径返回 `FileNotFoundError`。
3. **可选外层 `auditd` 封装命令（与 `evidence/matrix-summary.json` 保持 `outer_avc=0` / `outer_user_avc=0` / `denied=0` / `lost=[0,0]` 同口径）**：
   若运维方希望在 Ubuntu 24.04 上同样留存与三台 Rocky 同构的生命周期内核审计回执（前提：已预装并启动 `auditd.service` 且 `lost=0`），可在一次性 Ubuntu 24.04 VM 中以 root 执行以下外层封装（直接复用 `scripts/test-package-audit.py` 的无 `--rocky8-dbus` 校验模式）：

   ```bash
   sudo bash -euo pipefail <<'U24_AUDIT'
   export LC_ALL=C
   STAGE=/mnt/isg-v04-rehearsal
   cd "$STAGE/src"

   systemctl is-active --quiet auditd.service
   status_before=$(auditctl -s)
   grep -Eq '^enabled[[:space:]]+[12]$' <<< "$status_before"
   lost_before=$(awk '$1 == "lost" {print $2}' <<< "$status_before")
   [[ "$lost_before" = "0" ]] || { echo "audit lost counter is non-zero: $lost_before" >&2; exit 1; }

   audit_out=$(mktemp -d /var/tmp/isg-v04-ubuntu24-audit.XXXXXXXX)
   read -r audit_date audit_time < <(date '+%x %T')
   tag="isg-u24-$$-$(date +%s%N)"

   auditctl -m "${tag}-begin"
   python3 -B scripts/rehearse-v04.py --run --target ubuntu24.04 \
       --release-dir "$STAGE/v0.4.0/bundle" \
       --baseline-dir "$STAGE/v0.3.0" \
       --deb-dir "$STAGE/v0.4.0/deb" \
       --work-dir /var/tmp
   auditctl -m "${tag}-end"

   for _ in {1..50}; do
       rc=0
       ausearch --input-logs --raw --start "$audit_date" "$audit_time" > "$audit_out/lifecycle.audit" || rc=$?
       [[ $rc = 0 || $rc = 1 ]] || exit 1
       if grep -Fq -- "${tag}-end " "$audit_out/lifecycle.audit"; then break; fi
       sleep 0.2
   done
   grep -Fq -- "${tag}-end " "$audit_out/lifecycle.audit"

   lost_after=$(auditctl -s | awk '$1 == "lost" {print $2}')
   python3 -B scripts/test-package-audit.py "${tag}-begin" "${tag}-end" \
       --lost-start "$lost_before" --lost-end "$lost_after" \
       --receipt "$audit_out/lifecycle.json" < "$audit_out/lifecycle.audit"
   echo "Ubuntu 24.04 outer audit receipt: $audit_out/lifecycle.json"
   U24_AUDIT
   ```

4. **Ubuntu 22.04 与 Ubuntu 26.04 覆盖边界**：
   - `scripts/rehearse-v04.py` 仅内置 `ubuntu24.04` 目标；Ubuntu 22.04（`/lib` 布局，核心包 `20ebead7...`）与 Ubuntu 26.04（`/usr/lib` 布局，核心包 `b98970bc...`）的 `v0.3.0 -> v0.4.0 -> v0.3.0` 与 `--systemd`（含 `test-installed-compute.py`）验收由托管 GitHub Actions 的 `Ubuntu 22.04 VM / DEB / systemd` 与 `Ubuntu 26.04 VM / DEB / systemd` 作业（运行 `51285041715`、`51288594215`）覆盖。
   - 如需在本地一次性 VM 额外复验 22.04 或 26.04，应直接调用 `ISG_PACKAGE_OFFLINE=1 bash scripts/test-package.sh deb ... --systemd` 并另存独立回执，不可与 `ubuntu24.04` 混记或相互外推。

---

## 5. systemd 239 / 252 / 257 与 Enforcing 故障诊断矩阵

本节针对 [`packaging/systemd/isg-compute@.service`](../packaging/systemd/isg-compute@.service)、[`scripts/test-installed-compute.py`](../scripts/test-installed-compute.py) 与 [`scripts/test-package-audit.py`](../scripts/test-package-audit.py)，给出 EL 三个 systemd 主版本（239 / 252 / 257）及 Enforcing 下的挂载命名空间执行机理与故障排查速查表。

### 5.1 `isg-compute@.service` 挂载命名空间在 systemd 239 / 252 / 257 下的执行轨迹

对照 [`packaging/systemd/isg-compute@.service`](../packaging/systemd/isg-compute@.service)（`d1ff6b9` 第 42–46、59–190 行），PID 1 建立私有挂载命名空间的五步时序如下：

1. **挂载前路径解析**：`chase_all_symlinks()` 先在宿主机根文件系统上解析路径；此时 `/run/isg`、`/run/isg-compute`、`/run/isg-sim`、`/run/dbus` 与 `/run/udev/data` 均存在，因此不会在挂载前被剔除。
2. **字典序挂载执行**：systemd 按路径字典序先挂载 `/run`（`TemporaryFileSystem=/run:ro`，初始创建可写 `tmpfs`，延迟到 `make_read_only()` 再切换为 `MS_RDONLY`），随后才处理 `/run/{dbus,isg,isg-compute,isg-sim}`（`InaccessiblePaths=-...`）和 `/run/udev/data`（`BindReadOnlyPaths=-/run/udev/data`）。
3. **空 `tmpfs` 下的 `InaccessiblePaths` 静默跳过**：在刚挂载的空白 `/run` `tmpfs` 内，`mount_inaccessible()` 对 `/run/{dbus,isg,isg-compute,isg-sim}` 调用 `lstat()` 返回 `ENOENT`，因前缀 `-`（`ignore=true`）被静默跳过，既不暴露宿主机套接字，也不留下不可访问占位节点。
4. **回挂 udev 数据并只读封口**：`BindReadOnlyPaths=-/run/udev/data` 调用 `mkdir_p_label("/run/udev/data")`（创建 `udev_var_run_t` 或 `tmpfs_t` 目录）并绑定挂载宿主机 `/run/udev/data`，最后由 `make_read_only()` 将 `/run` 与 `/run/udev/data` 重新挂载为 `MS_RDONLY`。
5. **设备隔离与渲染节点绑定**：`PrivateDevices=yes` 叠加 64 条 `BindPaths=-/dev/dri/renderD128..191` 在无 GPU 的虚拟机上跳过不存在节点；若虚拟机挂载了虚拟 GPU（例如 `virtio-gpu` 生成 `/dev/dri/renderD128`），systemd 会自动创建并绑定挂载 `/dev/dri/renderD128`，此时需额外关注 Enforcing 下 `init_t` 对 `dri_device_t` 的挂载权限。

### 5.2 故障特征与诊断命令速查表（F1–F7，行号对应 `d1ff6b9` 原版 `v0.4.0`）

| 编号 | 故障特征（报错原文 / 退出状态） | 根因与受影响目标 | 精确诊断命令 |
| --- | --- | --- | --- |
| **F1** | `Installed compute worker: incomplete worker handshake`（`d1ff6b9` `test-installed-compute.py:33,149`）或 20 秒超时 | `isg-compute.socket`（`Accept=yes`）接受连接后，`isg-compute@<inst>.service` 在 `execve()` 之前因 **`status=226/NAMESPACE`**（或 `203/EXEC`、`217/USER`、`229/SELINUX_CONTEXT`）中止并关闭 fd 3，未发出 `{"type":"hello"}\n`。常见原因：`TemporaryFileSystem=/run:ro` 只读时机与 `mkdir_p_label("/run/udev/data")` 冲突、`InaccessiblePaths` 失败、虚拟 GPU 上 `BindPaths=-/dev/dri/renderD128` 失败，或 SELinux `init_t` 拒绝（systemd 239/252/257）。 | `journalctl -b --no-pager -u isg-compute.socket -u 'isg-compute@*'`; `systemctl status 'isg-compute@*' --no-pager`; `ausearch --input-logs --raw -m AVC,USER_AVC -ts recent`; `systemd-analyze verify /usr/lib/systemd/system/isg-compute.{socket,@.service}` |
| **F2** | `226/NAMESPACE` 伴随原始 `AVC` `avc: denied { mounton }`（或 `create`/`setattr`），`scontext=system_u:system_r:init_t:s0`；或非致命 `AVC` 导致最终审计核验失败（`d1ff6b9` `test-package.sh:777`） | **仅限原版 `v0.4.0`（`d1ff6b9`）打包的 `isg.te` `1.2`（第 21、98 行）**：原版 `1.2` **未**向 `init_t` 授予 `isg_service_runtime:dir` 的 `mounton`，依赖发行版 `targeted` 基础策略。当 PID 1 准备 `/run/udev/data`（`udev_var_run_t:dir`）、`/run`（`tmpfs_t:dir`）、宿主机 `/run/{isg,isg-compute,isg-sim,dbus}`（`isgd_runtime_t`/`isg_compute_runtime_t`/`isg_sim_runtime_t`/`system_dbusd_var_run_t`）或虚拟 `/dev/dri/renderD128`（`dri_device_t:chr_file`）时，任何缺失的 `init_t` `mounton` 或 `isg_compute_t` 权限都会触发 `226/NAMESPACE` 或在 Rocky 8/9/10 严格零 AVC 审计中失败。（注：当前 `HEAD` / `v0.5.0` 预发布分支的 [`packaging/selinux/isg.te`](../packaging/selinux/isg.te) **`1.3` 第 21、98 行已显式向 `init_t` 授予 `isg_service_runtime:dir` 的 `mounton`**，并由 `check-compute-policy.py` 校验 7 类目录 `mounton`，详见 [V04-PACKAGING.md](V04-PACKAGING.md) 与 [V05-PRERELEASE-NOTES.md](V05-PRERELEASE-NOTES.md)。） | `ausearch --input-logs -m AVC,USER_AVC -ts recent`; 查看 `$EVID/isg-package-audit.*/{lifecycle,runtime}.{audit,json}`; `ls -ldZ /run/isg* /run/dbus /run/udev/data /dev/dri /dev/dri/* 2>&1`; `python3 -B packaging/selinux/check-compute-policy.py`（需要离线策略查询时在独立分析机用 `sesearch`） |
| **F3** | `Installed compute worker: [Errno 13] Permission denied: '/proc/<pid>/root/run/...'`（`PermissionError`），或 `[Errno 20] Not a directory`（`NotADirectoryError`），或 `unexpected private namespace entry <path>`（`ValueError`） | `d1ff6b9` `test-installed-compute.py:96-100` **仅捕获 `FileNotFoundError`（`ENOENT`）**！若 `(root / hidden).lstat()` 遇到 `EACCES`（LSM/Yama/`hidepid` 阻断 `/proc/<pid>/root`，或被 `0000` 权限的 `InaccessiblePaths` 占位目录阻断遍历）会抛出未捕获 `PermissionError`；若目标被覆挂为 `inaccessible/reg` 占位文件会抛出 `NotADirectoryError`；若 `TemporaryFileSystem=/run:ro` 未隔离 `/run` 或 `PrivateDevices=yes` 泄漏 `/dev/*` 则 `lstat()` 成功并触发 `ValueError`。 | 在复现连接期间抓取活体挂载表：`cat /proc/<pid>/mountinfo`; `ls -la /proc/<pid>/root/run /proc/<pid>/root/dev /proc/<pid>/root/dev/dri`; `stat /proc/<pid>/root/run/isg 2>&1`; `sysctl kernel.yama.ptrace_scope`; `mount \| grep ' /proc '` |
| **F4** | `Installed compute worker: [Errno 2] No such file or directory: '/proc/<pid>/...'` 或 `activated unit MainPID differs` | [`crates/isg-compute-worker/src/transport.rs`](../crates/isg-compute-worker/src/transport.rs)（`d1ff6b9` 第 15 行）强制执行 **`START_TIMEOUT = 2s`**（从 accept 到收到 `Start` 命令）。在虚拟机 CPU 严重争抢、`systemctl show` 卡顿或 NSS 解析缓慢时，2 秒定时器会在 `worker_snapshot()`（`d1ff6b9` `test-installed-compute.py:152-155`）执行中途触发退出。 | `journalctl -b --no-pager -u 'isg-compute@*'`; `time systemctl show -p MainPID -p ActiveState isgd.service`; `cat /etc/nsswitch.conf` |
| **F5** | Rocky 8：`Package audit: systemd MainPID is not the expected distribution dbus-daemon identity`（`d1ff6b9` `test-package-audit.py:108-111`）或 `native Rocky 8 D-Bus identity changed`（`d1ff6b9` 第 561–562 行） | **`dbus-daemon` 正在运行已删除的旧可执行文件！** 在 Rocky 8 执行 `dnf install`/`dnf update` 升级磁盘上的 `dbus-daemon` 后未重启 `dbus.service`，导致 `/proc/<pid>/exe -> /usr/bin/dbus-daemon (deleted)`，`os.path.samefile(proc/"exe", "/usr/bin/dbus-daemon")` 返回 `False`（同时审计 `exe=` 也会无法匹配 `d1ff6b9` 第 26 行 `NOTICE` 正则）。**处置**：保留故障日志，重启 Rocky 8 VM 后重跑。 | `pid=$(systemctl show -p MainPID --value dbus.service); readlink -v /proc/$pid/exe; stat -Lc '%n %d:%i' /usr/bin/dbus-daemon /proc/$pid/exe; rpm -V dbus-daemon; cat /proc/$pid/attr/current` |
| **F6** | Rocky 8/9/10：`missing or duplicate policy-load syscall at serial <N>`（`d1ff6b9` `test-package-audit.py:154-155`）、`invalid kernel audit loss counts`（`d1ff6b9` 第 293–294 行）或 `Enforcing lifecycle test requires active auditd`（`d1ff6b9` `test-package.sh:83-87`） | (a) 存在 `-a never,task` 审计规则屏蔽了与 `MAC_POLICY_LOAD` 配对的 `type=SYSCALL`（`syscall=1`、`exe="/usr/sbin/load_policy"`），破坏 Rocky 8 `prove_load()`；(b) 内核审计缓冲区过小导致 6 次 SELinux 策略重载期间 `lost > 0`；(c) `auditd.service` 未运行或内核启动参数含 `audit=0`。 | `systemctl is-active auditd.service`; `auditctl -s`（要求 `enabled 1\|2`、`lost 0`、`backlog_limit >= 8192`）；`auditctl -l`（绝不可含 `-a never,task`）；`cat /proc/cmdline`; `ausearch --input-logs --raw -a <serial>` |
| **F7** | 来宾前置闸门拒绝启动（`d1ff6b9` `rehearse-v04.py:161-176`、`test-package.sh:56-78`、`isg.spec:189-194`） | 在物理机或容器内执行（必须 `systemd-detect-virt --vm` 返回 0 且 `--container` 返回 1）；存在残留 `isg`/`isg-gui` 包（含 `dpkg` 的 `rc` 残留状态）或 `/var/lib/isg{,-sim}` 非空；`/etc/systemd/system` 或 `/run/systemd/system` 残留单元/drop-in；预先存在 `isg-qa-watch`/`isg-qa-admin`/`isg-labpsu` 账户或 `isg-compute` 属于额外附加组（如 `video`）。 | `systemd-detect-virt --vm; echo vm=$?; systemd-detect-virt --container; echo ctr=$?`; `getenforce`; `rpm -qa 'isg*'` / `dpkg -l 'isg*'`; `ls -la /var/lib/isg /var/lib/isg-sim /etc/systemd/system/isg* 2>&1`; `getent passwd isg-compute isg-qa-watch isg-qa-admin isg-labpsu` |

---

## 6. 回执归档清单（严禁覆盖 RC `42792ff` 历史证据）

### 6.1 独立归档目录规范

本次 `d1ff6b9` 最终发布资产四机复验回执**必须另存至全新独立目录**（例如按 JST 日期命名的 `reverification-v0.4.0-d1ff6b9-20261225/`，下设 `rocky8/`、`rocky9/`、`rocky10/`、`ubuntu24.04/` 与新的总表 `matrix-summary-d1ff6b9.json`）。**严禁覆盖、修改或删除**历史 RC `42792ff` 的 `evidence/matrix-summary.json` 及相关证据。

归档前在每台来宾 VM 上采集不含敏感主机信息的环境快照（**切勿把内部测试机主机名、局域网 IP 或私有账户路径写入归档报告**）：

```bash
# 在每台来宾复验完成后收集通用环境快照（假设 EVID=/var/tmp/isg-v04-<target>-*）
{
    echo "timestamp_jst=$(TZ=Asia/Tokyo date '+%Y-%m-%dT%H:%M:%S%z')"
    echo "commit=d1ff6b9b783dd977ac7f215d55495eef3990ee88"
    echo "tag=v0.4.0"
    echo "tag_object=55a747e6a961d1bfd4441472f9a0f5f34afeae02"
    grep -E '^(ID|VERSION_ID|PRETTY_NAME)=' /etc/os-release
    echo "kernel=$(uname -r)"
    echo "arch=$(uname -m)"
    echo "glibc=$(getconf GNU_LIBC_VERSION)"
    echo "systemd=$(systemctl --version | head -n 1)"
    if command -v getenforce >/dev/null 2>&1; then
        echo "selinux=$(getenforce)"
    fi
    if command -v auditctl >/dev/null 2>&1 && systemctl is-active --quiet auditd.service; then
        echo "audit_status=$(auditctl -s | tr '\n' ';' | sed 's/;$//')"
    fi
} > "$EVID/environment.txt"
```

### 6.2 逐项签收核对清单

每完成一台虚拟机，将该台生成的 `/var/tmp/isg-v04-<target>-*`（以及 Ubuntu 24.04 可选的外层 `/var/tmp/isg-v04-ubuntu24-audit.*`）完整导出并逐项打勾：

- [ ] **溯源与哈希证明**：记录复验日期（JST）、提交 `d1ff6b9b783dd977ac7f215d55495eef3990ee88`、前置 SHA-256 闸门完整输出、所用 `v0.3.0` 与 `v0.4.0` 安装包及 `isg-0.4.0-src.tar.gz` 与 `--release-dir` 五 ELF 的实测 SHA-256。
- [ ] **运行环境快照**：`environment.txt`（OS `PRETTY_NAME`/`VERSION_ID`、内核版本、systemd 版本 239/252/257/255、glibc 版本、SELinux 模式、前后 `auditctl -s` 计数；已脱敏，无内部主机名）。
- [ ] **测试日志与退出状态**：`v04-e2e.log`、`package-roundtrip.log`、命令退出码 `0`、每台 `26/26` 套件计数（`v04=5`、`process=18`、`installed-unit=1`、`systemd=2`），以及 `test-installed-compute.py` 输出 JSON（含 `selinux`、`unit`、`private_endpoint_files`、`disconnected_worker_exited=true`、`final_unit_state`）。
- [ ] **SELinux 策略与套接字/文件标签证据（Rocky 8/9/10）**：`package-roundtrip.log` 中的 `matchpathcon -V`、`check-client.sh`、`check-compute-policy.py`、`check-provider-policy.py` 通过输出，覆盖 `/run/isg/isgd.sock`、`/run/isg-sim/device.sock`、`/run/isg-compute/worker.sock`、单元文件与工作进程域标签。
- [ ] **完整审计原文与结构化 JSON（Rocky 8/9/10；Ubuntu 24.04 若启用外层封装亦归档）**：
  - Rocky 8：`rocky8-dbus-identity.json`、`runtime.audit`、`lifecycle.audit`、`managed.json`、`restart.json`、`steady.json`、`held.json`、`lifecycle.json`、全部 `*.edge.json`、`StopUnit` 六件套（`runtime-inputs.json`、`runtime-sample.json`、`stop-bus-methods.log`、`stop-observer-peers.json`、`stop-job-bus.log`、`stop-job.json`），以及每一条 `dbus-daemon` `received policyload notice` 的原文与 `load_serial`/`serial`/`seqno`/`rpm_serial` 1-对-1 对照记录。
  - Rocky 9 / Rocky 10：`runtime.audit`、`lifecycle.audit`、`restart.json`、`steady.json`、`lifecycle.json`、全部 `*.edge.json`（确认 `lifecycle.json` 中 `raw_avc=0`、`raw_user_avc=0`、`denied=0`、`policyload_notices=[]`、`lost_start=0`、`lost_end=0`；汇总至 `matrix-summary-*.json` 对应 `outer_avc=0`、`outer_user_avc=0`、`policy_notices=[]`、`lost=[0, 0]`）。
  - Ubuntu 24.04（若运行外层封装）：`lifecycle.audit`、`lifecycle.json`（确认 `raw_avc=0`、`raw_user_avc=0`、`denied=0`、`lost_start=0`、`lost_end=0`）。
- [ ] **归档摘要封缄**：在每个目标归档目录与总归档目录生成 `SHA256SUMS`，并记录总归档 `evidence_sha256` 到 `matrix-summary-d1ff6b9.json`。
- [ ] **显式列出未执行项**（凡未运行项必须明确写为“未运行”，不得省略或推定通过）：
  - 若四台中有尚未完成的机型，逐台列出为“未运行”；
  - 固定注明：GitHub Actions 自托管 `full_rhel` 矩阵（RHEL 8/9/10）**未运行（按策略不启用）**；
  - 若未向测试传入 `ISG_PACKAGE_GUI_DISPLAY` / `ISG_SELINUX_GUI_DISPLAY`，注明“安装态桌面图形会话冒烟未运行（由托管 CI `gui-smoke` 与无显示依赖/帮助校验覆盖）”；
  - 固定注明：物理 NVIDIA / AMD GPU 硬件计算与调校验收**未包含在本次四机回执内**（另案按 [HARDWARE-ACCEPTANCE.md](HARDWARE-ACCEPTANCE.md) 与 [V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md](V04-PHYSICAL-GPU-ACCEPTANCE-PLAN.md) 执行并独立归档）。
