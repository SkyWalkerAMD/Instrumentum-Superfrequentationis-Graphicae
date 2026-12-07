#!/usr/bin/env bash
# Install dependencies from the two public binary channels, then test the RPM offline.
set -euo pipefail
export LC_ALL=C
if [[ $# != 2 ]]; then echo "Usage (in UBI): bash scripts/test-ubi.sh RELEASE_DIRECTORY PACKAGE" >&2; exit 2; fi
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
dnf -y --disablerepo='*' --enablerepo="$selected-baseos-rpms" --enablerepo="$selected-appstream-rpms" \
    install binutils diffutils python3 shadow-utils util-linux glibc-common systemd systemd-udev \
    policycoreutils libselinux-utils selinux-policy-targeted
ISG_PACKAGE_OFFLINE=1 bash "$root/scripts/test-package.sh" rpm "$1" "$2"
