#!/usr/bin/env bash
# Copies the newest nightly snapshot to a second Restic repository outside the home. Started by
# jadro-backup.service when a backup succeeded; settings come from backup.env and offsite.env.
set -euo pipefail
umask 077

status_dir=/var/lib/jadro-backup-status
started_at=$(date +%s)
destination=unverified
phase=offsite

publish_status() {
    local tmp
    tmp=$(mktemp "$status_dir/.offsite.XXXXXX") || return
    if ! printf '{"state":"%s","phase":"%s","destination":"%s","started_at":%s,"finished_at":%s,"exit_code":%s}\n' \
        "$1" "$phase" "$destination" "$started_at" "$2" "$3" > "$tmp" ||
        ! chgrp jadro-core "$tmp" || ! chmod 0640 "$tmp" || ! mv -Tf -- "$tmp" "$status_dir/offsite.json"; then
        rm -f -- "$tmp"
        return 1
    fi
}
finish() {
    local code=$? state=failed
    trap - EXIT
    [[ "$code" == 0 ]] && state=succeeded
    publish_status "$state" "$(date +%s)" "$code" || code=1
    exit "$code"
}
trap finish EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
publish_status running null null

: "${RESTIC_REPOSITORY:?backup.env names the nightly repository}"
: "${RESTIC_PASSWORD_FILE:?backup.env names its password file}"
: "${JADRO_OFFSITE_REPOSITORY:?offsite.env names the repository outside the home}"
: "${JADRO_OFFSITE_PASSWORD_FILE:?offsite.env names its password file}"
for secret in "$RESTIC_PASSWORD_FILE" "$JADRO_OFFSITE_PASSWORD_FILE"; do
    [[ -f "$secret" && ! -L "$secret" && "$(stat -c %u -- "$secret")" == 0 ]]
    (( (8#$(stat -c %a -- "$secret") & 077) == 0 ))
done
export RESTIC_FROM_REPOSITORY=$RESTIC_REPOSITORY RESTIC_FROM_PASSWORD_FILE=$RESTIC_PASSWORD_FILE
export RESTIC_REPOSITORY=$JADRO_OFFSITE_REPOSITORY RESTIC_PASSWORD_FILE=$JADRO_OFFSITE_PASSWORD_FILE
limit=()
if [[ -n "${JADRO_OFFSITE_UPLOAD_KIB:-}" ]]; then
    [[ "$JADRO_OFFSITE_UPLOAD_KIB" =~ ^[1-9][0-9]*$ ]]
    limit=(--limit-upload "$JADRO_OFFSITE_UPLOAD_KIB")
fi
restic cat config > /dev/null
destination=verified
publish_status running null null
# The first copy can take days. It doesn't lock the nightly repository, or the backups in the
# meantime couldn't tidy up; if they move data it was reading, what is already copied counts.
for attempt in 1 2 3; do
    if restic copy --no-lock "${limit[@]}" --tag jadro latest; then break; fi
    (( attempt < 3 ))
    sleep $((attempt * ${JADRO_OFFSITE_RETRY_SECONDS:-300}))
done
restic forget --prune --tag jadro --keep-daily "${JADRO_OFFSITE_KEEP_DAILY:-7}" \
    --keep-weekly "${JADRO_OFFSITE_KEEP_WEEKLY:-4}" --keep-monthly "${JADRO_OFFSITE_KEEP_MONTHLY:-6}"
restic check
phase=complete
