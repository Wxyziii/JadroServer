#!/usr/bin/env bash
# Sets up the backup copy outside the home, in any S3-compatible storage. Asks for the keys here,
# so they never leave this machine except to the storage itself. Run as root on the server.
set -euo pipefail
umask 077
here=$(cd "$(dirname -- "$0")" && pwd)
[[ "$(id -u)" == 0 ]] || { echo "Run this with sudo."; exit 1; }
[[ -f /etc/jadro/backup.env ]] || { echo "Set up the nightly backup first."; exit 1; }
[[ ! -e /etc/jadro/offsite.env ]] || { echo "/etc/jadro/offsite.env already exists; remove it to set this up anew."; exit 1; }
read -rp "Storage address (such as s3.eu-central-003.backblazeb2.com): " endpoint
read -rp "Bucket name: " bucket
read -rp "Key ID: " key
read -rsp "Secret key (not shown): " secret; echo
[[ "$endpoint" =~ ^[A-Za-z0-9.:-]+$ && "$bucket" =~ ^[a-z0-9.-]{3,63}$ && "$key" =~ ^[A-Za-z0-9/+=_-]+$ && "$secret" =~ ^[A-Za-z0-9/+=_-]+$ ]] ||
    { echo "One of these has characters that don't belong there."; exit 1; }
password=/etc/jadro/offsite-password
[[ -s "$password" ]] || openssl rand -base64 33 > "$password"
chmod 600 "$password"
export AWS_ACCESS_KEY_ID=$key AWS_SECRET_ACCESS_KEY=$secret
repository="s3:https://$endpoint/$bucket/jadro"
set -a; . /etc/jadro/backup.env; set +a
export RESTIC_FROM_REPOSITORY=$RESTIC_REPOSITORY RESTIC_FROM_PASSWORD_FILE=$RESTIC_PASSWORD_FILE
export RESTIC_REPOSITORY=$repository RESTIC_PASSWORD_FILE=$password
restic cat config >/dev/null 2>&1 || restic init --copy-chunker-params
restic cat config >/dev/null
printf 'JADRO_OFFSITE_REPOSITORY=%s\nJADRO_OFFSITE_PASSWORD_FILE=%s\nAWS_ACCESS_KEY_ID=%s\nAWS_SECRET_ACCESS_KEY=%s\n' \
    "$repository" "$password" "$key" "$secret" > /etc/jadro/offsite.env
install -m 0755 "$here/backup-offsite.sh" /opt/jadro/tools/backup-offsite
install -m 0644 "$here/jadro-backup-offsite.service" /etc/systemd/system/
install -d /etc/systemd/system/jadro-backup.service.d
printf '[Unit]\nOnSuccess=jadro-backup-offsite.service\n' > /etc/systemd/system/jadro-backup.service.d/20-offsite.conf
printf '{"state":"never_run"}\n' > /var/lib/jadro-backup-status/offsite.json
chgrp jadro-core /var/lib/jadro-backup-status/offsite.json; chmod 640 /var/lib/jadro-backup-status/offsite.json
systemctl daemon-reload
systemctl start --no-block jadro-backup-offsite.service
echo
echo "The first copy has started; after that one follows every nightly backup."
echo "Write these down and keep them OUTSIDE your home. Without them nobody can open the copy:"
echo "  Repository: $repository"
echo "  Password:   $(cat "$password")"
echo "  and the storage account's own login."
