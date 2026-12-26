#!/usr/bin/env bash
# Exercise the DEB DEBIAN/postinst configure_identity() account-hygiene gate on
# Ubuntu 22.04/24.04/26.04 with zero extra package dependencies, restoring host
# account databases cleanly without touching systemd or udev state.
set -euo pipefail
export LC_ALL=C
export PATH="/usr/sbin:/sbin:/usr/bin:/bin:${PATH:-}"

if [[ $# -gt 1 ]]; then
    echo "Usage: bash scripts/test-deb-postinst-hygiene.sh [packaging/deb/postinst | isg_*.deb]" >&2
    exit 2
fi

if [[ $(id -u) -ne 0 ]]; then
    echo "test-deb-postinst-hygiene.sh must run as root inside a disposable VM or container." >&2
    exit 1
fi

root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
source_arg=${1:-"$root/packaging/deb/postinst"}

if [[ ! -f $source_arg ]]; then
    echo "postinst or DEB not found: $source_arg" >&2
    exit 1
fi

for db in /etc/passwd /etc/group /etc/shadow; do
    if [[ ! -f $db || -L $db ]]; then
        echo "Expected regular local account database: $db" >&2
        exit 1
    fi
done

real_getent=$(command -v getent)
if [[ -z $real_getent ]]; then
    echo "Missing required command: getent" >&2
    exit 1
fi

work=$(mktemp -d -- "${TMPDIR:-/tmp}/isg-deb-postinst-hygiene.XXXXXXXX")
chmod 0700 "$work"
backup="$work/backup"
mkdir -p "$backup"

backed_up=()
for db in /etc/passwd /etc/group /etc/shadow /etc/gshadow; do
    if [[ -f $db && ! -L $db ]]; then
        cp -p -- "$db" "$backup/$(basename -- "$db")"
        backed_up+=("$db")
    fi
done

restore_dbs() {
    local db base
    for db in "${backed_up[@]}"; do
        base=$(basename -- "$db")
        if [[ -f $backup/$base ]]; then
            cp -p -- "$backup/$base" "$db"
        fi
    done
}

cleanup() {
    restore_dbs
    rm -rf -- "$work"
}
trap cleanup EXIT

postinst_script="$work/deb-postinst.sh"

case "$source_arg" in
    *.deb)
        control_dir="$work/control"
        mkdir -p "$control_dir"
        dpkg-deb -e "$source_arg" "$control_dir"
        if [[ ! -f $control_dir/postinst || ! -s $control_dir/postinst ]]; then
            echo "DEB has missing or empty DEBIAN/postinst: $source_arg" >&2
            exit 1
        fi
        cp -- "$control_dir/postinst" "$postinst_script"
        ;;
    *)
        cp -- "$source_arg" "$postinst_script"
        if [[ ! -s $postinst_script ]]; then
            echo "Empty postinst script: $source_arg" >&2
            exit 1
        fi
        ;;
esac

/bin/sh -n "$postinst_script"
if ! grep -Eq '^[[:space:]]*configure_identity([[:space:]]|$)' "$postinst_script"; then
    echo "Extracted postinst does not invoke configure_identity: $source_arg" >&2
    exit 1
fi

run_identity() {
    ISG_POSTINST="$postinst_script" /bin/sh -eu -c 'set -- __hygiene_noop__; . "$ISG_POSTINST"; configure_identity'
}

assert_postinst_fails() {
    local label=$1 expected=$2
    shift 2
    local out rc=0
    out=$("$@" 2>&1) || rc=$?
    if [[ $rc -eq 0 ]]; then
        echo "FAIL [$label]: postinst configure_identity unexpectedly succeeded" >&2
        exit 1
    fi
    if [[ $out != *"$expected"* ]]; then
        echo "FAIL [$label]: expected error containing '$expected', got: $out" >&2
        exit 1
    fi
    printf 'PASS [rejected %s]: %s\n' "$label" "${out%%$'\n'*}"
}

assert_postinst_passes() {
    local label=$1
    shift
    local out rc=0
    out=$("$@" 2>&1) || rc=$?
    if [[ $rc -ne 0 ]]; then
        echo "FAIL [$label]: postinst configure_identity failed with rc=$rc: $out" >&2
        exit 1
    fi
    printf 'PASS [accepted %s]\n' "$label"
}

prepare_clean_account() {
    restore_dbs
    # Ensure a pristine baseline containing a valid locked local isg-compute account.
    if ! run_identity >/dev/null 2>&1; then
        if getent -s files passwd isg-compute >/dev/null 2>&1; then
            /usr/sbin/userdel isg-compute >/dev/null 2>&1 || true
        fi
        if getent -s files group isg-compute >/dev/null 2>&1; then
            /usr/sbin/groupdel isg-compute >/dev/null 2>&1 || true
        fi
        run_identity
    fi
}

# 1. Clean fresh creation (remove any pre-existing isg-compute in the disposable copy).
restore_dbs
if getent -s files passwd isg-compute >/dev/null 2>&1; then
    /usr/sbin/userdel isg-compute >/dev/null 2>&1 || true
fi
if getent -s files group isg-compute >/dev/null 2>&1; then
    /usr/sbin/groupdel isg-compute >/dev/null 2>&1 || true
fi
assert_postinst_passes "clean fresh install" run_identity

# 2. Clean pre-existing locked local account (upgrade/re-configure path).
assert_postinst_passes "clean locked local account" run_identity

# 3. Duplicate local GID on isg-compute -> MUST FAIL.
prepare_clean_account
compute_gid=$(getent -s files group isg-compute | cut -d: -f3)
printf 'isg-dup-gid:x:%s:\n' "$compute_gid" >> /etc/group
assert_postinst_fails "duplicate local GID" "shares a local GID" run_identity

# 4. Duplicate local UID on isg-compute -> MUST FAIL.
prepare_clean_account
compute_uid=$(id -u isg-compute)
compute_gid=$(id -g isg-compute)
printf 'isg-dup-uid:x:%s:%s:dup:/nonexistent:/usr/sbin/nologin\n' "$compute_uid" "$compute_gid" >> /etc/passwd
assert_postinst_fails "duplicate local UID" "shares a local UID" run_identity

# 5a. Unlocked password (active shadow hash) -> MUST FAIL.
prepare_clean_account
if [[ -x /usr/sbin/chpasswd ]] && printf 'isg-compute:HygieneTestPass123!\n' | /usr/sbin/chpasswd -c SHA512 2>/dev/null; then
    :
else
    /usr/sbin/usermod -p '$6$isghygiene$5k9K3mN8pQ2rT6vX1yZ4aB7cD0eF3gH6iJ9kL2mN5oP8qR1sT4uV7wX0yZ3aB6cD9eF2gH5iJ8kL1mN4oP7q.' isg-compute
fi
assert_postinst_fails "unlocked shadow password" "locked password" run_identity

# 5b. Empty password (NP / blank shadow field 2) -> MUST FAIL.
prepare_clean_account
/usr/sbin/usermod -p '' isg-compute
assert_postinst_fails "empty shadow password (NP)" "locked password" run_identity

# 6a. Non-local mocked getent (passwd differs from files backend) -> MUST FAIL.
prepare_clean_account
compute_uid=$(id -u isg-compute)
compute_gid=$(id -g isg-compute)
fake_uid=$((compute_uid + 1000))
mock_passwd_bin="$work/mock-getent-passwd"
mkdir -p "$mock_passwd_bin"
cat > "$mock_passwd_bin/getent" <<EOF
#!/bin/sh
if [ "\$#" -eq 2 ] && [ "\$1" = "passwd" ] && [ "\$2" = "isg-compute" ]; then
    printf 'isg-compute:x:%s:%s:Nonlocal directory user:/home/isg-compute:/usr/sbin/nologin\n' '${fake_uid}' '${compute_gid}'
    exit 0
fi
exec '${real_getent}' "\$@"
EOF
chmod 0755 "$mock_passwd_bin/getent"
assert_postinst_fails "non-local mocked getent passwd" "local, non-root UID" \
    env PATH="$mock_passwd_bin:$PATH" ISG_POSTINST="$postinst_script" \
    /bin/sh -eu -c 'set -- __hygiene_noop__; . "$ISG_POSTINST"; configure_identity'

# 6b. Non-local mocked getent (group GID differs from files backend) -> MUST FAIL.
prepare_clean_account
compute_gid=$(getent -s files group isg-compute | cut -d: -f3)
fake_gid=$((compute_gid + 1000))
mock_group_bin="$work/mock-getent-group"
mkdir -p "$mock_group_bin"
cat > "$mock_group_bin/getent" <<EOF
#!/bin/sh
if [ "\$#" -eq 2 ] && [ "\$1" = "group" ] && [ "\$2" = "isg-compute" ]; then
    printf 'isg-compute:x:%s:rogue-remote-member\n' '${fake_gid}'
    exit 0
fi
exec '${real_getent}' "\$@"
EOF
chmod 0755 "$mock_group_bin/getent"
assert_postinst_fails "non-local mocked getent group (GID)" "local /etc/group" \
    env PATH="$mock_group_bin:$PATH" ISG_POSTINST="$postinst_script" \
    /bin/sh -eu -c 'set -- __hygiene_noop__; . "$ISG_POSTINST"; configure_identity'

# 6c. Non-local mocked getent (same GID, extra remote member) -> MUST FAIL.
prepare_clean_account
compute_gid=$(getent -s files group isg-compute | cut -d: -f3)
mock_group_member_bin="$work/mock-getent-group-member"
mkdir -p "$mock_group_member_bin"
cat > "$mock_group_member_bin/getent" <<EOF
#!/bin/sh
if [ "\$#" -eq 2 ] && [ "\$1" = "group" ] && [ "\$2" = "isg-compute" ]; then
    printf 'isg-compute:x:%s:rogue-remote-member\n' '${compute_gid}'
    exit 0
fi
exec '${real_getent}' "\$@"
EOF
chmod 0755 "$mock_group_member_bin/getent"
assert_postinst_fails "non-local mocked getent group (member)" "purely local" \
    env PATH="$mock_group_member_bin:$PATH" ISG_POSTINST="$postinst_script" \
    /bin/sh -eu -c 'set -- __hygiene_noop__; . "$ISG_POSTINST"; configure_identity'

# 7. Interactive login shell on isg-compute -> MUST FAIL.
prepare_clean_account
/usr/sbin/usermod -s /bin/sh isg-compute
assert_postinst_fails "login shell (/bin/sh)" "non-login shell" run_identity

# 8. Non-'x' password field in /etc/passwd -> MUST FAIL.
prepare_clean_account
awk -F: -v OFS=: '$1 == "isg-compute" { $2 = "*" } { print }' /etc/passwd > "$work/passwd.mut"
cat "$work/passwd.mut" > /etc/passwd
assert_postinst_fails "non-x /etc/passwd field" "shadowed /etc/passwd" run_identity

# 9. Rogue video supplementary group on isg-compute -> MUST FAIL.
prepare_clean_account
if ! getent group video >/dev/null 2>&1; then
    /usr/sbin/groupadd --system video
fi
/usr/sbin/usermod -aG video isg-compute
assert_postinst_fails "rogue video supplementary group" "unexpected supplementary GID" run_identity

# 10. Re-locking a clean local account -> MUST PASS.
prepare_clean_account
/usr/sbin/usermod -p '!' isg-compute
assert_postinst_passes "clean re-locked local account (!)" run_identity
/usr/sbin/usermod -p '!!' isg-compute
assert_postinst_passes "clean re-locked local account (!!)" run_identity

echo "All DEB DEBIAN/postinst account-hygiene checks passed."
