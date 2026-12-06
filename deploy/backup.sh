#!/usr/bin/env bash
set -euo pipefail
umask 077

# State lives on the OS volume so an unavailable USB disk can still be reported.
status_dir=/var/lib/jadro-backup-status
stage=/var/lib/jadro-backup
install -d -m 0700 "$stage"
exec 9>"$stage/.lock"
flock -n 9
install -d -o root -g jadro-core -m 0750 "$status_dir"

retention_count() {
    [[ "$1" =~ ^[1-9][0-9]?$ ]] || { echo "Invalid backup retention value" >&2; return 1; }
    printf '%s\n' "$1"
}

started_at=$(date +%s)
phase=destination
destination=unverified
snapshot="$stage/core.db"

publish_status() {
    local state=$1 finished_at=$2 exit_code=$3 tmp
    tmp=$(mktemp "$status_dir/.status.XXXXXX") || return
    if ! printf '{"state":"%s","phase":"%s","destination":"%s","started_at":%s,"finished_at":%s,"exit_code":%s}\n' \
        "$state" "$phase" "$destination" "$started_at" "$finished_at" "$exit_code" > "$tmp" ||
        ! chgrp jadro-core "$tmp" || ! chmod 0640 "$tmp" || ! mv -Tf -- "$tmp" "$status_dir/latest.json"; then
        rm -f -- "$tmp"
        return 1
    fi
}

finish() {
    local code=$? state=failed finished_at
    trap - EXIT
    rm -f -- "$snapshot" || :
    if [[ "$code" == 0 ]]; then
        state=succeeded
    fi
    finished_at=$(date +%s)
    if ! publish_status "$state" "$finished_at" "$code"; then
        echo 'Could not publish backup outcome' >&2
        if [[ "$code" == 0 ]]; then
            code=1
        fi
    elif ! python3 "$(dirname -- "$0")/backup-inventory.py" append-history "$status_dir"; then
        echo 'Could not update backup attempt history' >&2
    fi
    exit "$code"
}

trap finish EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
publish_status running null null

: "${JADRO_BACKUP_MOUNT:?Select the mounted USB backup filesystem}"
: "${JADRO_BACKUP_UUID:?Provide the USB filesystem UUID}"
: "${JADRO_BACKUP_PATHS:?Provide a root-owned list of paths}"
: "${RESTIC_PASSWORD_FILE:?Configure a secret file}"
: "${RESTIC_REPOSITORY:?Configure a local Restic repository under the USB mount}"
mount=$(realpath "$JADRO_BACKUP_MOUNT")
repo=$(realpath -m "$RESTIC_REPOSITORY")
[[ "$repo" == "$mount/"* ]]
mountpoint -q "$mount"
exec 8<"$mount"
mount_handle="/proc/$$/fd/8"
[[ "$(findmnt --mountpoint "$mount" -no UUID)" == "$JADRO_BACKUP_UUID" ]]
live_mount_id=$(stat -Lc '%d:%i' "$mount")
pinned_mount_id=$(stat -Lc '%d:%i' "$mount_handle")
[[ "$live_mount_id" == "$pinned_mount_id" ]]
mount_options=$(findmnt --mountpoint "$mount" -no VFS-OPTIONS)
[[ -n "$mount_options" ]]
IFS=, read -ra mount_options <<< "$mount_options"
for option in "${mount_options[@]}"; do
    [[ "$option" != ro ]]
done
destination=verified
# Keep every Restic operation on the opened mount even if that mount is detached.
export RESTIC_REPOSITORY="$mount_handle/${repo#"$mount/"}"
export RESTIC_PASSWORD_FILE

phase=database
publish_status running null null
test -f /var/lib/jadro-core/core.db
sqlite3 -readonly /var/lib/jadro-core/core.db ".timeout 5000" ".backup $snapshot"
[[ "$(sqlite3 -readonly "$snapshot" 'PRAGMA quick_check;')" == ok ]]

phase=backup
publish_status running null null
restic backup --tag jadro --files-from-verbatim "$JADRO_BACKUP_PATHS" "$snapshot"
phase=repository_check
publish_status running null null
restic check
phase=retention
publish_status running null null
daily=$(retention_count "${JADRO_BACKUP_KEEP_DAILY:-7}")
weekly=$(retention_count "${JADRO_BACKUP_KEEP_WEEKLY:-4}")
monthly=$(retention_count "${JADRO_BACKUP_KEEP_MONTHLY:-6}")
if [[ "${JADRO_BACKUP_MANAGED_RETENTION:-0}" == 1 ]]; then
    requested=$(python3 "$(dirname -- "$0")/backup-inventory.py" requested-retention)
    if [[ -n "$requested" ]]; then
        read -r daily weekly monthly <<< "$requested"
    fi
fi
restic forget --tag jadro --keep-daily "$daily" --keep-weekly "$weekly" --keep-monthly "$monthly"
python3 "$(dirname -- "$0")/backup-inventory.py" "$mount_handle" "$status_dir" "$daily" "$weekly" "$monthly"
phase=complete
