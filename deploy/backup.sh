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

# Validate the entire host policy before creating any snapshot.
protected_file() {
    local mode
    [[ -f "$1" && ! -L "$1" && "$(stat -c %u -- "$1")" == 0 ]] || return 1
    mode=$(stat -c %a -- "$1") || return 1
    (( (8#$mode & $2) == 0 ))
}
protected_file "$RESTIC_PASSWORD_FILE" 077
protected_file "$JADRO_BACKUP_PATHS" 022
selection=(--files-from-verbatim "$JADRO_BACKUP_PATHS")
if [[ -n "${JADRO_BACKUP_EXCLUDES:-}" ]]; then
    protected_file "$JADRO_BACKUP_EXCLUDES" 022
    selection+=(--exclude-file "$JADRO_BACKUP_EXCLUDES")
fi
# Game servers come and go, and each has volumes of its own: those there are tonight.
# An ARK world is taken as it lies too: Jadro's own copies of it only exist once its map has run.
if [[ -n "${JADRO_BACKUP_GAME_VOLUMES:-}" ]]; then
    volumes=$(realpath "$JADRO_BACKUP_GAME_VOLUMES")
    find "$volumes" -mindepth 1 -maxdepth 1 -type d \
        \( -name 'jadro-game-*-data' -o -name 'jadro-game-*-backups' \
        -o -name 'jadro-ark-*-saved' -o -name 'jadro-ark-cluster-*' \) \
        -print > "$stage/game-volumes.txt"
    if [[ -s "$stage/game-volumes.txt" ]]; then
        selection+=(--files-from-verbatim "$stage/game-volumes.txt")
    fi
fi
# Disks backed up whole, such as Drive's. An unmounted one is an empty folder: everything else is
# still saved, but the run fails and no older snapshot is removed.
missing_disks=()
if [[ -n "${JADRO_BACKUP_DISKS:-}" ]]; then
    IFS=: read -ra disks <<< "$JADRO_BACKUP_DISKS"
    : > "$stage/disks.txt"
    for disk in "${disks[@]}"; do
        [[ "$disk" == /* ]]
        if mountpoint -q "$disk"; then
            printf '%s\n' "$disk" >> "$stage/disks.txt"
            selection+=(--exclude "$disk/lost+found")
        else
            missing_disks+=("$disk")
        fi
    done
    if [[ -s "$stage/disks.txt" ]]; then
        selection+=(--files-from-verbatim "$stage/disks.txt")
    fi
fi
check_options=()
case "${JADRO_BACKUP_CHECK_PERCENT:-0}" in
    0) ;;
    100) check_options+=(--read-data) ;;
    [1-9]|[1-9][0-9]) check_options+=("--read-data-subset=$JADRO_BACKUP_CHECK_PERCENT%") ;;
    *) echo 'Invalid repository check percentage' >&2; exit 1 ;;
esac

daily=$(retention_count "${JADRO_BACKUP_KEEP_DAILY:-7}")
weekly=$(retention_count "${JADRO_BACKUP_KEEP_WEEKLY:-4}")
monthly=$(retention_count "${JADRO_BACKUP_KEEP_MONTHLY:-6}")
if [[ "${JADRO_BACKUP_MANAGED_RETENTION:-0}" == 1 ]]; then
    requested=$(python3 "$(dirname -- "$0")/backup-inventory.py" requested-retention)
    if [[ -n "$requested" ]]; then
        read -r daily weekly monthly <<< "$requested"
    fi
fi
phase=database
publish_status running null null
test -f /var/lib/jadro-core/core.db
sqlite3 -readonly /var/lib/jadro-core/core.db ".timeout 5000" ".backup $snapshot"
[[ "$(sqlite3 -readonly "$snapshot" 'PRAGMA quick_check;')" == ok ]]

phase=backup
publish_status running null null
snapshot_id=$(restic backup --json --tag jadro "${selection[@]}" "$snapshot" |
    python3 "$(dirname -- "$0")/backup-inventory.py" backup-id)
phase=repository_check
publish_status running null null
restic check "${check_options[@]}"
# A successful backup can still omit SQLite due to an exclusion rule.
# Require a byte-identical readback before expiring any older snapshot.
restic dump "$snapshot_id" "$snapshot" | cmp -s -- "$snapshot" -
if (( ${#missing_disks[@]} )); then
    phase=drive
    echo "Not mounted, so not backed up: ${missing_disks[*]}" >&2
    exit 1
fi
phase=retention
publish_status running null null
# Pruning frees the space of forgotten snapshots; without it the repository only grows.
restic forget --prune --tag jadro --keep-daily "$daily" --keep-weekly "$weekly" --keep-monthly "$monthly"
python3 "$(dirname -- "$0")/backup-inventory.py" "$mount_handle" "$status_dir" "$daily" "$weekly" "$monthly"
phase=complete
