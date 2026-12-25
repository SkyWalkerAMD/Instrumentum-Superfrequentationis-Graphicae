#!/usr/bin/env bash
# Exercise the RPM %pre account-hygiene gate on Rocky 8/9/10 containers with
# zero extra RPM dependencies, restoring host account databases cleanly.
set -euo pipefail
export LC_ALL=C

if [[ $# -gt 1 ]]; then
    echo "Usage: bash scripts/test-rpm-pre-hygiene.sh [packaging/rpm/isg.spec | isg-*.rpm]" >&2
    exit 2
fi

if [[ $(id -u) -ne 0 ]]; then
    echo "test-rpm-pre-hygiene.sh must run as root inside a disposable container." >&2
    exit 1
fi

root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
source_arg=${1:-"$root/packaging/rpm/isg.spec"}

if [[ ! -f $source_arg ]]; then
    echo "Spec or RPM not found: $source_arg" >&2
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

work=$(mktemp -d -- "${TMPDIR:-/tmp}/isg-rpm-pre-hygiene.XXXXXXXX")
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

pre_script="$work/rpm-pre.sh"

extract_pre_from_spec() {
    local spec=$1 out=$2 in_pre=0 line
    : > "$out"
    while IFS= read -r line || [[ -n $line ]]; do
        if [[ $in_pre -eq 0 ]]; then
            if [[ $line =~ ^%pre([[:space:]]|$) ]]; then
                in_pre=1
            fi
        else
            if [[ $line =~ ^%(description|prep|build|install|check|post|preun|postun|trigger|files|changelog|package|verifyscript)([[:space:]]|$) ]]; then
                break
            fi
            printf '%s\n' "$line" >> "$out"
        fi
    done < "$spec"
    if [[ $in_pre -eq 0 || ! -s $out ]]; then
        echo "Failed to extract %pre scriptlet from $spec" >&2
        exit 1
    fi
}

case "$source_arg" in
    *.rpm)
        rpm -qp --queryformat '%{PREIN}\n' "$source_arg" > "$pre_script"
        if [[ ! -s $pre_script ]]; then
            echo "RPM has empty %pre scriptlet: $source_arg" >&2
            exit 1
        fi
        ;;
    *)
        extract_pre_from_spec "$source_arg" "$pre_script"
        ;;
esac

/bin/sh -n "$pre_script"

run_pre() {
    local arg=${1:-1}
    /bin/sh "$pre_script" "$arg"
}

assert_pre_fails() {
    local label=$1
    shift
    local out rc=0
    out=$("$@" 2>&1) || rc=$?
    if [[ $rc -eq 0 ]]; then
        echo "FAIL [$label]: %pre unexpectedly succeeded" >&2
        exit 1
    fi
    printf 'PASS [rejected %s]: %s\n' "$label" "${out%%$'\n'*}"
}

assert_pre_passes() {
    local label=$1
    shift
    local out rc=0
    out=$("$@" 2>&1) || rc=$?
    if [[ $rc -ne 0 ]]; then
        echo "FAIL [$label]: %pre failed with rc=$rc: $out" >&2
        exit 1
    fi
    printf 'PASS [accepted %s]\n' "$label"
}

prepare_clean_account() {
    restore_dbs
    # Ensure a pristine baseline containing a valid locked local isg-compute account.
    if ! run_pre 1 >/dev/null 2>&1; then
        # If the starting container already had an account, reset to fresh creation first.
        if getent -s files passwd isg-compute >/dev/null 2>&1; then
            /usr/sbin/userdel isg-compute >/dev/null 2>&1 || true
        fi
        if getent -s files group isg-compute >/dev/null 2>&1; then
            /usr/sbin/groupdel isg-compute >/dev/null 2>&1 || true
        fi
        run_pre 1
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
assert_pre_passes "clean fresh install" run_pre 1

# 2. Clean pre-existing locked local account (upgrade path).
assert_pre_passes "clean locked local account" run_pre 2

# 3. Duplicate local GID on isg-compute -> MUST FAIL.
prepare_clean_account
compute_gid=$(getent -s files group isg-compute | cut -d: -f3)
printf 'isg-dup-gid:x:%s:\n' "$compute_gid" >> /etc/group
assert_pre_fails "duplicate local GID" run_pre 1

# 4. Duplicate local UID on isg-compute -> MUST FAIL.
prepare_clean_account
compute_uid=$(id -u isg-compute)
compute_gid=$(id -g isg-compute)
printf 'isg-dup-uid:x:%s:%s:dup:/nonexistent:/sbin/nologin\n' "$compute_uid" "$compute_gid" >> /etc/passwd
assert_pre_fails "duplicate local UID" run_pre 1

# 5a. Unlocked password (PS / active shadow hash) -> MUST FAIL.
prepare_clean_account
if [[ -x /usr/sbin/chpasswd ]] && printf 'isg-compute:HygieneTestPass123!\n' | /usr/sbin/chpasswd -c SHA512 2>/dev/null; then
    :
else
    /usr/sbin/usermod -p '$6$isghygiene$5k9K3mN8pQ2rT6vX1yZ4aB7cD0eF3gH6iJ9kL2mN5oP8qR1sT4uV7wX0yZ3aB6cD9eF2gH5iJ8kL1mN4oP7q.' isg-compute
fi
assert_pre_fails "unlocked password (PS)" run_pre 1

# 5b. Empty password (NP / blank shadow field 2) -> MUST FAIL.
prepare_clean_account
/usr/sbin/usermod -p '' isg-compute
assert_pre_fails "empty password (NP)" run_pre 1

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
    printf 'isg-compute:x:%s:%s:Nonlocal directory user:/home/isg-compute:/sbin/nologin\n' '${fake_uid}' '${compute_gid}'
    exit 0
fi
exec '${real_getent}' "\$@"
EOF
chmod 0755 "$mock_passwd_bin/getent"
assert_pre_fails "non-local mocked getent passwd" env PATH="$mock_passwd_bin:$PATH" /bin/sh "$pre_script" 1

# 6b. Non-local mocked getent (group differs from files backend) -> MUST FAIL.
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
assert_pre_fails "non-local mocked getent group" env PATH="$mock_group_bin:$PATH" /bin/sh "$pre_script" 1

# 7. Rogue video group membership on isg-compute -> MUST FAIL.
prepare_clean_account
if ! getent group video >/dev/null 2>&1; then
    /usr/sbin/groupadd --system video
fi
/usr/sbin/usermod -aG video isg-compute
assert_pre_fails "rogue video supplementary group" run_pre 1

# 8. Re-locking a clean local account -> MUST PASS.
prepare_clean_account
/usr/sbin/usermod -p '!!' isg-compute
assert_pre_passes "clean re-locked local account" run_pre 1

echo "All RPM %pre account-hygiene checks passed."
