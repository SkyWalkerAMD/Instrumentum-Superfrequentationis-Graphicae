#!/usr/bin/env bash
# Resolve prerequisites from public Red Hat repositories, then test the RPMs offline.
set -euo pipefail
export LC_ALL=C
if [[ $# -ne 3 && $# -ne 5 && $# -ne 7 ]]; then
    echo "Usage (in UBI): bash scripts/test-ubi.sh RELEASE_DIRECTORY CORE GUI [--upgrade-from OLD_CORE [--upgrade-from-gui OLD_GUI]]" >&2
    exit 2
fi
if [[ $# -ge 5 && $4 != --upgrade-from || $# -eq 7 && $6 != --upgrade-from-gui ]]; then
    echo "Expected --upgrade-from OLD_CORE [--upgrade-from-gui OLD_GUI]" >&2
    exit 2
fi
root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
. /etc/os-release
major=${VERSION_ID%%.*}
[[ $ID = rhel && $(uname -m) = x86_64 ]]
case "$major" in
    8|9) prefixes=("ubi-$major" "ubi-$major-for-x86_64") ;;
    10) prefixes=("ubi-10-for-x86_64" "ubi-10") ;;
    *) echo "Unsupported UBI version $VERSION_ID" >&2; exit 2 ;;
esac
# RHEL 10's repo file spells out $basearch in the section name; DNF expands it.
ids=$(awk '/^\[[^]]+\][[:space:]]*$/ {
    sub(/^\[/, ""); sub(/\][[:space:]]*$/, ""); gsub(/\$\{basearch\}|\$basearch/, "x86_64"); print
}' /etc/yum.repos.d/ubi.repo)
selected=
for prefix in "${prefixes[@]}"; do
    if grep -Fxq "$prefix-baseos-rpms" <<< "$ids" && grep -Fxq "$prefix-appstream-rpms" <<< "$ids"; then
        selected=$prefix
        break
    fi
done
if [[ -z $selected ]]; then echo "Could not find the public UBI $major BaseOS/AppStream pair." >&2; exit 1; fi
printf 'UBI public repositories: %s-baseos-rpms %s-appstream-rpms\n' "$selected" "$selected"
channels=(--disablerepo='*' --enablerepo="$selected-baseos-rpms" --enablerepo="$selected-appstream-rpms"
          '--setopt=*.skip_if_unavailable=False')
dnf -y "${channels[@]}" install binutils diffutils findutils python3 shadow-utils util-linux cpio glibc-common systemd systemd-udev \
    policycoreutils libselinux-utils selinux-policy-targeted
crb="$selected-codeready-builder-rpms"
if grep -Fxq "$crb" <<< "$ids"; then channels+=(--enablerepo="$crb"); fi
xkb='libxkbcommon-x11.so.0()(64bit)'
providers=$(dnf -q "${channels[@]}" --refresh repoquery --whatprovides "$xkb" --queryformat 'ISG-PROVIDER:%{name}.%{arch}')
gap=0
if grep -q '^ISG-PROVIDER:' <<< "$providers" || rpm -q --whatprovides "$xkb" >/dev/null; then
    # Install just provider RPMs here; the lifecycle gate installs the ISG packages.
    requires=$(rpm -qp --requires "$3")
    mapfile -t libraries < <(awk '/\(64bit\)$|^hicolor-icon-theme$/' <<< "$requires" | sort -u)
    dnf -y "${channels[@]}" install "${libraries[@]}"
else
    gap=1
    printf 'Public UBI %s reports no provider for %s. Core upgrade/E2E and desktop RPM contents will be verified.\n' "$major" "$xkb"
fi
ISG_UBI_MISSING_XKB_X11=$gap ISG_PACKAGE_OFFLINE=1 bash "$root/scripts/test-package.sh" rpm "$@"
