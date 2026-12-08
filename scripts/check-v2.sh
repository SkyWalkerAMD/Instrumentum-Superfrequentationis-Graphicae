#!/usr/bin/env bash
# Run as root inside a complete Rocky 8 x86-64-v2 guest.
set -euo pipefail
export LC_ALL=C

if [[ $# -lt 1 || $# -gt 2 ]]; then
    echo "Usage (inside the VM): sudo bash scripts/check-v2.sh RELEASE_DIRECTORY [--headless|--desktop]" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
bindir=$(realpath -- "$1")
phase=${2:-all}
case "$phase" in all|--headless|--desktop) ;; *) echo "Unknown phase: $phase" >&2; exit 2 ;; esac
. /etc/os-release
if [[ $EUID != 0 || $ID != rocky || ${VERSION_ID%%.*} != 8 || $(uname -m) != x86_64 ||
      $(getconf GNU_LIBC_VERSION) != "glibc 2.28" || $(cat /proc/1/comm) != systemd ]]; then
    echo "The v2 gate requires root in a booted x86_64 Rocky 8 guest with glibc 2.28 and systemd PID 1." >&2
    exit 1
fi
if systemd-detect-virt --container --quiet || ! systemd-detect-virt --vm --quiet; then
    echo "The v2 gate requires a full system VM." >&2
    exit 1
fi
python3 - <<'PY'
from pathlib import Path

required = set("lm fpu cx8 cmov mmx fxsr sse sse2 cx16 lahf_lm ssse3 sse4_1 sse4_2 popcnt".split())
above_v2 = set("avx avx2 bmi1 bmi2 f16c fma movbe abm lzcnt xsave xsaveopt xsavec".split())
cpus = []
for line in Path("/proc/cpuinfo").read_text().splitlines():
    name, _, value = line.partition(":")
    if name.strip() == "flags":
        cpus.append(set(value.split()))
if not cpus:
    raise SystemExit("kernel did not report x86 CPU flags")
for index, flags in enumerate(cpus):
    missing = required - flags
    if not {"pni", "sse3"} & flags:
        missing.add("sse3")
    extra = (above_v2 & flags) | {f for f in flags if f.startswith("avx512")}
    if missing or extra:
        raise SystemExit("CPU {}: missing={!r} above-v2={!r}".format(index, sorted(missing), sorted(extra)))
print("{} online vCPU(s) meet the Nehalem/v2 gate".format(len(cpus)))
PY
printf 'Guest: %s, %s, kernel %s, %s\n' "$PRETTY_NAME" "$(systemd-detect-virt --vm)" "$(uname -r)" "$(getconf GNU_LIBC_VERSION)"
bash "$root/scripts/check-elf.sh" "$bindir"
if ! getent group isg-admin >/dev/null; then groupadd --system isg-admin; fi
cd -- "$root"
if [[ $phase != --desktop ]]; then
    for name in isgd isgctl isg-sim isg-compute-worker; do
        env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list "$bindir/$name"
    done
    ISG_BINDIR="$bindir" bash tests/run-e2e.sh
fi
if [[ $phase != --headless ]]; then
    env -i LC_ALL=C /lib64/ld-linux-x86-64.so.2 --list "$bindir/isg-gui"
    work=$(mktemp -d /run/isg-v2-gui.XXXXXXXX)
    trap 'rm -rf -- "$work"' EXIT
    chown "nobody:$(id -gn nobody)" "$work"
    runuser -u nobody -- env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" XDG_RUNTIME_DIR="$work" XDG_CACHE_HOME="$work" \
        LC_ALL=C LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe LP_NUM_THREADS=1 ISG_BINDIR="$bindir" \
        xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' python3 -B scripts/test-v2-gui.py
fi
