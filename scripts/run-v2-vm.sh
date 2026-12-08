#!/usr/bin/env bash
# Boot the pinned Rocky image; the forwarded SSH port is the guest's only network route.
set -euo pipefail
export LC_ALL=C
umask 077
if [[ $# -lt 2 || $# -gt 3 ]]; then
    echo "Usage (Linux): bash scripts/run-v2-vm.sh RELEASE_DIRECTORY RPM_REPOSITORY [LOCAL_QCOW2]" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
bindir=$(realpath -- "$1")
rpms=$(realpath -- "$2")
[[ -r $rpms/repodata/repomd.xml ]] || { echo "Prepare the local Rocky RPM repository first." >&2; exit 1; }
[[ -r $root/tests/run-e2e.sh ]] || { echo "Missing tests/run-e2e.sh in the source checkout." >&2; exit 1; }
bash "$root/scripts/check-elf.sh" "$bindir"
image_name=Rocky-8-GenericCloud-Base-8.10-20240528.0.x86_64.qcow2
image_url="https://download.rockylinux.org/pub/rocky/8.10/images/x86_64/$image_name"
# SHA256 from the adjacent, dated .qcow2.CHECKSUM published by Rocky.
image_sha=e56066c58606191e96184de9a9183a3af33c59bcbd8740d8b10ca054a7a89c14
work=$(mktemp -d -- "${TMPDIR:-$(dirname -- "$bindir")}/isg-v2.XXXXXXXX")
pid=
cleanup() {
    if [[ -n $pid ]]; then
        kill -TERM "$pid" 2>/dev/null || :
        for _ in {1..20}; do
            if ! kill -0 "$pid" 2>/dev/null; then break; fi
            sleep 0.25
        done
        kill -KILL "$pid" 2>/dev/null || :
        wait "$pid" 2>/dev/null || :
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
if [[ $# = 3 ]]; then
    base=$(realpath -- "$3")
else
    base="$work/$image_name"
    curl --proto '=https' --proto-redir '=https' --tlsv1.2 --fail --location --retry 3 --retry-max-time 900 \
        --connect-timeout 20 --max-time 900 --output "$base" "$image_url"
fi
actual=$(sha256sum < "$base")
if [[ ${actual%% *} != "$image_sha" ]]; then echo "Rocky cloud image SHA-256 mismatch." >&2; exit 1; fi
printf 'Rocky cloud image %s SHA256 %s\n' "$image_name" "$image_sha"
qemu-img create -q -f qcow2 -F qcow2 -b "$base" "$work/disk.qcow2"
ssh-keygen -q -t ed25519 -C isg-ci -N '' -f "$work/login"
ssh-keygen -q -t ed25519 -C isg-v2 -N '' -f "$work/host"
# Pass neither private key on a command line. NoCloud supplies a per-boot
# host key so even the first SSH connection uses strict host authentication.
python3 - "$work" <<'PY'
from pathlib import Path
import json
import sys

work = Path(sys.argv[1])
host_public = (work / "host.pub").read_text().strip()
config = {
    "users": [{"name": "isgci", "lock_passwd": True, "shell": "/bin/bash",
               "sudo": ["ALL=(ALL) NOPASSWD:ALL"],
               "ssh_authorized_keys": [(work / "login.pub").read_text().strip()]}],
    "ssh_pwauth": False, "disable_root": True, "ssh_deletekeys": True,
    "package_update": False, "package_upgrade": False,
    "ssh_keys": {"ed25519_private": (work / "host").read_text(), "ed25519_public": host_public},
    "ssh": {"emit_keys_to_console": False}, "ssh_quiet_keygen": True,
}
(work / "user-data").write_text("#cloud-config\n" + json.dumps(config) + "\n")
(work / "meta-data").write_text("instance-id: {}\nlocal-hostname: isg-v2\n".format(work.name))
(work / "known_hosts").write_text("isg-v2-guest " + host_public + "\n")
PY
cloud-localds "$work/seed.img" "$work/user-data" "$work/meta-data"
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
qemu-system-x86_64 -accel tcg,thread=multi -machine pc -cpu Nehalem-v1 -smp 2 -m 3072 \
    -drive "file=$work/disk.qcow2,if=virtio,format=qcow2" \
    -drive "file=$work/seed.img,if=virtio,format=raw,readonly=on" \
    -nic "user,model=virtio-net-pci,restrict=on,hostfwd=tcp:127.0.0.1:$port-:22" \
    -object rng-random,filename=/dev/urandom,id=isg-rng -device virtio-rng-pci,rng=isg-rng \
    -display none -monitor none -serial "file:$work/serial.log" -no-reboot >"$work/qemu.log" 2>&1 &
pid=$!
ssh_cmd=(ssh -F /dev/null -i "$work/login" -p "$port" -o BatchMode=yes -o IdentitiesOnly=yes
    -o StrictHostKeyChecking=yes -o HostKeyAlias=isg-v2-guest -o HostKeyAlgorithms=ssh-ed25519
    -o "UserKnownHostsFile=$work/known_hosts" -o GlobalKnownHostsFile=/dev/null -o ConnectTimeout=5
    -o ServerAliveInterval=15 -o ServerAliveCountMax=3 isgci@127.0.0.1)
deadline=$((SECONDS + 600))
until timeout 8 "${ssh_cmd[@]}" true >/dev/null 2>&1; do
    if ! kill -0 "$pid" 2>/dev/null; then
        cat "$work/qemu.log" >&2
        echo "QEMU exited before the guest became ready." >&2
        exit 1
    fi
    if (( SECONDS >= deadline )); then echo "Timed out waiting for the pinned guest SSH key." >&2; exit 1; fi
    sleep 2
done
remote() { timeout --kill-after=10s 15m "${ssh_cmd[@]}" "$@"; }
remote 'sudo cloud-init status --wait && sudo install -dm0755 /opt/isg-v2/{src,release,rpms}'
tar -C "$root" -cf - .cargo scripts tests docs packaging licenses crates Cargo.toml Cargo.lock README.md LICENSE |
    remote 'sudo tar --no-same-owner -xf - -C /opt/isg-v2/src'
tar -C "$bindir" -cf - isgd isgctl isg-sim isg-gui isg-compute-worker BUILD-INFO SHA256SUMS |
    remote 'sudo tar --no-same-owner -xf - -C /opt/isg-v2/release'
tar -C "$rpms" -cf - . | remote 'sudo tar --no-same-owner -xf - -C /opt/isg-v2/rpms'
# The original image has platform-python but lacks python3 and readelf.
# Use the local repository, allowing modular EL8 RPMs with Rocky's package signatures.
remote 'sudo tee /etc/yum.repos.d/isg-v2.repo >/dev/null' <<'REPO'
[isg-v2]
name=Rocky 8 signed offline guest packages
baseurl=file:///opt/isg-v2/rpms
enabled=0
module_hotfixes=1
gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-rockyofficial
REPO
remote 'sudo dnf -y --disablerepo="*" --enablerepo=isg-v2 --setopt=install_weak_deps=false \
    install binutils diffutils python36 shadow-utils util-linux && rpm -q glibc binutils diffutils python36 shadow-utils util-linux'
timeout --kill-after=15s 35m "${ssh_cmd[@]}" \
    'cd /opt/isg-v2/src && sudo bash scripts/check-v2.sh /opt/isg-v2/release --headless'
# The server phase ran while the guest still had its cloud-image graphics inventory.
remote 'cd /opt/isg-v2/src && xargs sudo dnf -y --disablerepo="*" --enablerepo=isg-v2 \
    --setopt=install_weak_deps=false install < scripts/v2-desktop-rpms.txt'
timeout --kill-after=15s 12m "${ssh_cmd[@]}" \
    'cd /opt/isg-v2/src && sudo bash scripts/check-v2.sh /opt/isg-v2/release --desktop'
