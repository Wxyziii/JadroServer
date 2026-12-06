#!/usr/bin/env bash
# This test runs on a disposable GitHub-hosted Ubuntu runner.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$EUID" == 0 ]] || exit 2
test ! -e /opt/jadro
test ! -e /etc/jadro
test ! -e /var/lib/jadro-core
workspace=$(pwd)
stage=$(mktemp -d)
mount_dir="$stage/backup"
drive_mount=$(mktemp -d /mnt/jadro-ci-drive.XXXXXX)
mkdir "$mount_dir"
cleanup() {
    systemctl stop jadro-agent jadro-core || true
    if mountpoint -q "$drive_mount"; then
        umount "$drive_mount"
    fi
    rmdir -- "$drive_mount"
    if mountpoint -q "$mount_dir"; then
        umount "$mount_dir"
    fi
}
trap cleanup EXIT
umask 077
apt-get update -qq
apt-get install -y -qq restic sqlite3
bash deploy/install.sh --fresh-host stage-a "$workspace/target/release"
bash deploy/install.sh --fresh-host stage-a "$workspace/target/release"
bash deploy/install.sh --fresh-host stage-b "$workspace/target/release"

printf '%s\n' 'JADRO_SAMPLE_SECONDS=5' 'JADRO_MONITORED_UNITS=jadro-ci-failure.service' >> /etc/jadro/agent.env
systemd-run --unit=jadro-ci-failure.service /bin/false
python3 deploy/provision.py stage-a "$workspace/target/release" --machine staging-agent
python3 deploy/provision.py stage-a "$workspace/target/release" --machine staging-agent
install -m 0644 /etc/jadro/ca/ca.pem "$stage/ca.pem"
base=https://localhost:8443
printf 'header = "Authorization: Bearer %s"\n' "$(cat /etc/jadro/core/admin-token)" > "$stage/curl.conf"
machine=$(curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/machines" |
    python3 -c 'import json,sys; items=json.load(sys.stdin)["items"]; assert len(items)==1; print(items[0]["id"])')
test -n "$machine"
test ! -e /etc/jadro/agent/enroll-token

for attempt in {1..15}; do
    failures=$(curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/machines/$machine/notifications" |
        python3 -c 'import json,sys; print(sum(r["kind"]=="service.failed" and r["target"]=="jadro-ci-failure.service" for r in json.load(sys.stdin)["items"]))')
    [[ "$failures" == 1 ]] && break
    sleep 1
done
[[ "$failures" == 1 ]]

# Only the temporary file inside this runner is formatted.
truncate -s 256M "$stage/backup.img"
mkfs.ext4 -q "$stage/backup.img"
mount -o loop "$stage/backup.img" "$mount_dir"
uuid=$(findmnt --mountpoint "$mount_dir" -no UUID)
test -n "$uuid"
openssl rand -hex 32 > "$stage/restic-password"
printf 'restore marker\n' > "$stage/example.txt"
printf '%s\n' "$stage/example.txt" > "$stage/paths"
export RESTIC_REPOSITORY="$mount_dir/repository" RESTIC_PASSWORD_FILE="$stage/restic-password"
restic init
cat > /etc/jadro/backup.env <<EOF
JADRO_BACKUP_MOUNT=$mount_dir
JADRO_BACKUP_UUID=$uuid
JADRO_BACKUP_PATHS=$stage/paths
RESTIC_REPOSITORY=$RESTIC_REPOSITORY
RESTIC_PASSWORD_FILE=$RESTIC_PASSWORD_FILE
EOF
# Reject a mismatched mount identity before exercising Restic.
cp /etc/jadro/backup.env "$stage/backup.env"
sed -i 's/^JADRO_BACKUP_UUID=.*/JADRO_BACKUP_UUID=wrong-test-uuid/' /etc/jadro/backup.env
if systemctl start jadro-backup; then
    echo "Backup unexpectedly passed with a mismatched destination UUID" >&2
    exit 1
fi
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/status" |
    python3 -c 'import json,sys; x=json.load(sys.stdin); assert x["state"]=="failed" and x["phase"]=="destination" and x["destination"]=="unverified"'
install -m 0600 "$stage/backup.env" /etc/jadro/backup.env
systemctl start jadro-backup
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/status" |
    python3 -c 'import json,sys; x=json.load(sys.stdin); assert x["state"]=="succeeded" and x["phase"]=="complete" and x["destination"]=="verified" and x["exit_code"]==0'
restic restore latest --target "$stage/restored"
cmp -- "$stage/example.txt" "$stage/restored$stage/example.txt"
restored_db="$stage/restored/var/lib/jadro-backup/core.db"
[[ "$(sqlite3 -readonly "$restored_db" 'PRAGMA integrity_check')" == ok ]]
[[ "$(sqlite3 -readonly "$restored_db" 'SELECT count(*) FROM machines')" == 1 ]]

truncate -s 128M "$stage/drive.img"
mkfs.ext4 -q "$stage/drive.img"
mount -o loop "$stage/drive.img" "$drive_mount"
drive_uuid=$(findmnt --mountpoint "$drive_mount" -no UUID)
test -n "$drive_uuid"
install -d -m 0700 -o jadro-core -g jadro-core "$drive_mount/users"
install -d -m 0755 /etc/systemd/system/jadro-core.service.d
printf '[Service]\nReadWritePaths=%s/users\n' "$drive_mount" > /etc/systemd/system/jadro-core.service.d/drive.conf
printf 'JADRO_DRIVE_MOUNT=%s\nJADRO_DRIVE_UUID=%s\n' "$drive_mount" "$drive_uuid" >> /etc/jadro/core.env
systemctl daemon-reload

for release in stage-b stage-a; do
    bash deploy/activate.sh "$release" "$base/readyz" "$stage/ca.pem"
    [[ "$(readlink /opt/jadro/current)" == "/opt/jadro/releases/$release" ]]
    systemctl is-active --quiet jadro-agent
done

python3 - "$base" "$stage" <<'PY'
import json
import ssl
import sys
import urllib.request
from pathlib import Path

base, stage = sys.argv[1:]
tls = ssl.create_default_context(cafile=str(Path(stage) / "ca.pem"))
admin = Path("/etc/jadro/core/admin-token").read_text().strip()
def request(path, token=None, body=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    data = None if body is None else json.dumps(body).encode()
    with urllib.request.urlopen(urllib.request.Request(base+path,data,headers),context=tls,timeout=5) as response:
        return json.load(response) if response.status != 201 or path == "/v1/operators" else None

credentials = {"username":"staging-member","password":__import__("secrets").token_urlsafe(24)}
request("/v1/operators",admin,credentials | {"role":"member"})
member = request("/v1/session",body=credentials)
request("/v1/drive/directories",member["token"],{"path":"test"})
assert request("/v1/drive/entries",member["token"])["items"][0]["name"] == "test"
print("Drive worked under systemd on the UUID-verified staging mount")
PY

core_pid=$(systemctl show --property MainPID --value jadro-core)
agent_pid=$(systemctl show --property MainPID --value jadro-agent)
python3 - "$core_pid" "$agent_pid" <<'PY'
import os
from pathlib import Path
import sys
import time

pids = sys.argv[1:]
def cpu():
    return sum(sum(map(int, Path(f"/proc/{pid}/stat").read_text().rsplit(")",1)[1].split()[11:13])) for pid in pids)
first = cpu()
time.sleep(20)
total = (cpu() - first) / os.sysconf("SC_CLK_TCK")
rss_kib = sum(int(next(line.split()[1] for line in Path(f"/proc/{pid}/status").read_text().splitlines() if line.startswith("VmRSS:"))) for pid in pids)
print(f"Ubuntu systemd combined RSS: {rss_kib/1024:.2f} MiB; CPU seconds over 20s: {total:.3f}")
PY
