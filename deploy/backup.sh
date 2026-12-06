#!/usr/bin/env bash
set -euo pipefail
umask 077
: "${JADRO_BACKUP_MOUNT:?Select the mounted USB backup filesystem}"
: "${JADRO_BACKUP_UUID:?Provide the USB filesystem UUID}"
: "${JADRO_BACKUP_PATHS:?Provide a root-owned list of paths}"
: "${RESTIC_PASSWORD_FILE:?Configure a secret file}"
: "${RESTIC_REPOSITORY:?Configure a local Restic repository under the USB mount}"
mount=$(realpath "$JADRO_BACKUP_MOUNT")
repo=$(realpath -m "$RESTIC_REPOSITORY")
[[ "$repo" == "$mount/"* ]]
mountpoint -q "$mount"
[[ "$(findmnt --mountpoint "$mount" -no UUID)" == "$JADRO_BACKUP_UUID" ]]
export RESTIC_REPOSITORY="$repo"
export RESTIC_PASSWORD_FILE
stage=/var/lib/jadro-backup
install -d -m 0700 "$stage"
exec 9>"$stage/.lock"
flock -n 9
snapshot="$stage/core.db"
trap 'rm -f -- "$snapshot"' EXIT
test -f /var/lib/jadro-core/core.db
sqlite3 -readonly /var/lib/jadro-core/core.db ".timeout 5000" ".backup $snapshot"
[[ "$(sqlite3 -readonly "$snapshot" 'PRAGMA quick_check;')" == ok ]]
restic backup --tag jadro --files-from-verbatim "$JADRO_BACKUP_PATHS" "$snapshot"
restic check
restic forget --tag jadro --keep-daily 7 --keep-weekly 4 --keep-monthly 6
