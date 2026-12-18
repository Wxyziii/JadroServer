#!/usr/bin/env bash
# This test runs on a disposable GitHub-hosted Ubuntu runner.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$EUID" == 0 ]] || exit 2
test ! -e /opt/jadro
test ! -e /etc/jadro
test ! -e /var/lib/jadro-core
workspace=$(pwd)
stage=$(mktemp -d)
mount_dir=$(mktemp -d /srv/jadro-ci-backup.XXXXXX)
drive_mount=$(mktemp -d /srv/jadro-ci-drive.XXXXXX)
cleanup() {
    systemctl stop jadro-backup.timer jadro-agent jadro-core || true
    if mountpoint -q "$drive_mount"; then
        umount "$drive_mount"
    fi
    rmdir -- "$drive_mount"
    if mountpoint -q "$mount_dir"; then
        umount "$mount_dir"
    fi
    rmdir -- "$mount_dir"
}
trap cleanup EXIT
umask 077
apt-get update -qq
apt-get install -y -qq restic sqlite3
python3 -m unittest discover -s scripts -p test_backup_restic.py
bash deploy/install.sh --fresh-host stage-a "$workspace/target/release"
[[ "$(stat -c %a /opt/jadro)" == 755 ]]
bash deploy/install.sh --fresh-host stage-a "$workspace/target/release"
bash deploy/install.sh --fresh-host stage-b "$workspace/target/release"

printf '%s\n' 'JADRO_SAMPLE_SECONDS=5' 'JADRO_MONITORED_UNITS=jadro-ci-failure.service' >> /etc/jadro/agent.env
systemd-run --unit=jadro-ci-failure.service /bin/false
# Format only the disposable Drive image inside this hosted runner.
truncate -s 128M "$stage/drive.img"
mkfs.ext4 -q "$stage/drive.img"
mount -o loop "$stage/drive.img" "$drive_mount"
drive_uuid=$(findmnt --mountpoint "$drive_mount" -no UUID)
test -n "$drive_uuid"
python3 deploy/provision.py stage-a "$workspace/target/release" --machine staging-agent --drive "$drive_mount" "$drive_uuid"
python3 deploy/provision.py stage-a "$workspace/target/release" --machine staging-agent --drive "$drive_mount" "$drive_uuid"
install -m 0644 /etc/jadro/ca/ca.pem "$stage/ca.pem"
base=https://localhost:8443
printf 'header = "Authorization: Bearer %s"\n' "$(cat /etc/jadro/core/admin-token)" > "$stage/curl.conf"
machine=$(curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/machines" |
    python3 -c 'import json,sys; items=json.load(sys.stdin)["items"]; assert len(items)==1; print(items[0]["id"])')
test -n "$machine"
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/machines/$machine/telemetry?limit=1" |
    python3 -c 'import json,sys; x=json.load(sys.stdin)["items"][0]["sample"]; m=x["hardware"]["memory"]; assert m["total_bytes"]>=x["memory_used_bytes"] and m["swap"]["total_bytes"]>=m["swap"]["used_bytes"]'
test ! -e /etc/jadro/agent/enroll-token

for attempt in {1..15}; do
    failures=$(curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/machines/$machine/notifications" |
        python3 -c 'import json,sys; print(sum(r["kind"]=="service.failed" and r["target"]=="jadro-ci-failure.service" for r in json.load(sys.stdin)["items"]))')
    [[ "$failures" == 1 ]] && break
    sleep 1
done
[[ "$failures" == 1 ]]

# Only the temporary file inside this runner is formatted.
truncate -s 768M "$stage/backup.img"
mkfs.ext4 -q "$stage/backup.img"
mount -o loop "$stage/backup.img" "$mount_dir"
uuid=$(findmnt --mountpoint "$mount_dir" -no UUID)
test -n "$uuid"
printf 'restore marker\n' > "$stage/example.txt"
printf '%s\n' /etc/jadro "$stage/example.txt" > /etc/jadro/backup-paths.txt
python3 deploy/provision-backup.py "$mount_dir" "$uuid" --init-empty --verify
systemctl is-enabled --quiet jadro-backup.timer
systemctl stop jadro-backup.timer
export RESTIC_REPOSITORY="$mount_dir/restic" RESTIC_PASSWORD_FILE=/etc/jadro-backup-password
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
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/inventory" |
    python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["available_bytes"]>0 and d["retention"]=={"daily":7,"weekly":4,"monthly":6} and d["snapshots"]'
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/history" |
    python3 -c 'import json,sys; x=json.load(sys.stdin)["items"]; assert [run["state"] for run in x[:3]]==["succeeded","failed","succeeded"] and x[1]["destination"]=="unverified"'
printf '[Service]\nEnvironment=JADRO_BACKUP_MANUAL=1\nEnvironment=JADRO_BACKUP_MANAGE_RETENTION=1\nEnvironment=JADRO_BACKUP_MANAGE_SCHEDULE=1\nReadWritePaths=/var/lib/jadro-backup-requests\n' > /etc/systemd/system/jadro-core.service.d/70-jadro-backup-requests.conf
systemctl daemon-reload
printf '[Service]\nEnvironment=JADRO_BACKUP_STATUS_MOUNT=%s\nEnvironment=JADRO_BACKUP_STATUS_UUID=%s\n' \
    "$mount_dir" "$uuid" > /etc/systemd/system/jadro-core.service.d/71-jadro-backup-destination.conf
systemctl daemon-reload
systemctl enable --now jadro-backup-request.path
systemctl restart jadro-core
curl -fsS --retry 10 --retry-connrefused --retry-delay 1 --cacert "$stage/ca.pem" "$base/readyz"
[[ "$(curl -sS -o /dev/null -w '%{http_code}' --cacert "$stage/ca.pem" -X POST "$base/v1/backups/runs")" == 401 ]]
printf '\nJADRO_BACKUP_MANAGED_RETENTION=1\n' >> /etc/jadro/backup.env
retention_url="$base/v1/backups/retention"
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$retention_url" |
    python3 -c 'import json,sys; assert json.load(sys.stdin)=={"policy":None}'
disabled_code=$(curl -sS -o /dev/null -w '%{http_code}' --config "$stage/curl.conf" --cacert "$stage/ca.pem" \
    -X PUT -H 'Content-Type: application/json' -d '{"policy":{"daily":8,"weekly":4,"monthly":6},"confirm":false}' "$retention_url")
[[ "$disabled_code" == 400 ]]
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" \
    -X PUT -H 'Content-Type: application/json' -d '{"policy":{"daily":8,"weekly":4,"monthly":6},"confirm":true}' "$retention_url" |
    python3 -c 'import json,sys; assert json.load(sys.stdin)["policy"]["daily"]==8'
[[ "$(curl -sS -o /dev/null -w '%{http_code}' --config "$stage/curl.conf" --cacert "$stage/ca.pem" -X POST "$base/v1/backups/runs")" == 202 ]]
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/destination" |
    python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["state"]=="available" and d["capacity_bytes"]>=d["available_bytes"]>0'
echo "Manual backup request accepted by Core"
recorded=0
for attempt in {1..15}; do
    recorded=$(curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/history" |
        python3 -c 'import json,sys; x=json.load(sys.stdin)["items"]; print(int(len(x)>=4 and x[0]["state"]=="succeeded"))')
    [[ "$recorded" == 1 ]] && break
    sleep 1
done
if [[ "$recorded" != 1 ]]; then
    systemctl --no-pager status jadro-backup-request.path jadro-backup-request.service jadro-backup.service || true
    exit 1
fi
[[ "$(sqlite3 -readonly /var/lib/jadro-core/core.db "SELECT count(*) FROM audit WHERE action='backup.requested'")" == 1 ]]
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/run-health" |
    python3 -c 'import json,sys; run=json.load(sys.stdin); assert run["state"]=="succeeded" and run["finished_at"]>=run["started_at"]'
[[ "$(curl -sS -o /dev/null -w '%{http_code}' --cacert "$stage/ca.pem" "$base/v1/backups/run-health")" == 401 ]]
schedule_url="$base/v1/backups/schedule"
[[ "$(curl -sS -o /dev/null -w '%{http_code}' --cacert "$stage/ca.pem" "$schedule_url")" == 401 ]]
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$schedule_url" |
    python3 -c 'import json,sys; assert json.load(sys.stdin)=={"requested":None,"applied":None,"state":"default"}'
systemctl start jadro-backup.timer jadro-backup-schedule.path
schedule=$(python3 -c 'from datetime import datetime, timedelta, timezone; import json; t=datetime.now(timezone.utc)+timedelta(hours=3); print(json.dumps({"policy":{"hour_utc":t.hour,"minute_utc":t.minute,"weekdays":[0,1,2,3,4,5,6]}}))')
schedule_request() {
    curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" -X PUT \
        -H 'Content-Type: application/json' -d "$1" "$schedule_url" >/dev/null
}
await_schedule() {
    for attempt in {1..15}; do
        if curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$schedule_url" |
            python3 -c 'import json,sys; result=json.load(sys.stdin); value=json.loads(sys.argv[1])["policy"]; assert result=={"requested":value,"applied":value,"state":"default" if value is None else "applied"}' "$1"; then
            return
        fi
        sleep 1
    done
    systemctl --no-pager status jadro-backup-schedule.service || true
    return 1
}
schedule_request "$schedule"
[[ "$(stat -c '%a:%U:%G' /var/lib/jadro-backup-requests/schedule.json)" == 640:jadro-core:jadro-core ]]
await_schedule "$schedule"
grep -q '^OnCalendar=.* UTC$' /etc/systemd/system/jadro-backup.timer.d/50-jadro-schedule.conf
schedule_request '{"policy":null}'
await_schedule '{"policy":null}'
[[ ! -e /etc/systemd/system/jadro-backup.timer.d/50-jadro-schedule.conf ]]
systemctl stop jadro-backup-schedule.path jadro-backup.timer
echo "Typed backup schedule applied and restored without changing retention."
status_file=/var/lib/jadro-backup-status/latest.json
systemctl stop jadro-backup.service
cp -p "$status_file" "$stage/backup-latest.json"
echo '{"state":"running","phase":"backup","destination":"verified","started_at":1796515180,"finished_at":null,"exit_code":null}' > "$status_file"
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/run-health" |
    python3 -c 'import json,sys; assert json.load(sys.stdin)=={"state":"stale","started_at":1796515180,"finished_at":None}'
cp -p "$stage/backup-latest.json" "$status_file"
curl -fsS --config "$stage/curl.conf" --cacert "$stage/ca.pem" "$base/v1/backups/inventory" |
    python3 -c 'import json,sys; assert json.load(sys.stdin)["retention"]=={"daily":8,"weekly":4,"monthly":6}'
restic restore latest --target "$stage/restored"
cmp -- "$stage/example.txt" "$stage/restored$stage/example.txt"
restored_db="$stage/restored/var/lib/jadro-backup/core.db"
[[ "$(sqlite3 -readonly "$restored_db" 'PRAGMA integrity_check')" == ok ]]
[[ "$(sqlite3 -readonly "$restored_db" 'SELECT count(*) FROM machines')" == 1 ]]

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
assert request("/v1/drive/search?contains=test",member["token"])["items"][0]["path"] == "test"
print("Drive worked under systemd on the UUID-verified staging mount")
PY


# Exercise a second mounted volume under the production service sandbox.
install -d -m 0700 -o jadro-core -g jadro-core "$mount_dir/users"
python3 - "$drive_mount" "$drive_uuid" <<'PY'
import json
from pathlib import Path
import sys
primary, primary_uuid = sys.argv[1:]
volumes = {"primary": {"name": "Primary", "root": {"path": primary, "uuid": primary_uuid}}}
Path("/etc/jadro/drive-volumes.json").write_text(json.dumps({"default": "primary", "volumes": volumes}))
PY
chgrp jadro-core /etc/jadro/drive-volumes.json
chmod 0640 /etc/jadro/drive-volumes.json
if python3 deploy/drive-registry.py register test-secondary --name Secondary --mount "$mount_dir" --uuid 00000000-0000-4000-8000-000000000001; then
    echo "Registry accepted mismatched filesystem UUID" >&2
    exit 1
fi
python3 deploy/drive-registry.py register test-secondary --name Secondary --mount "$mount_dir" --uuid "$uuid" --shares-backup-device
if python3 deploy/drive-registry.py unregister test-secondary --confirm-remove test-secondary; then
    echo "Registry allowed unregistering while Core was active" >&2
    exit 1
fi
systemctl stop jadro-core
python3 deploy/drive-registry.py unregister test-secondary --confirm-remove test-secondary
test -d "$mount_dir/users"
python3 deploy/drive-registry.py register test-secondary --name Secondary --mount "$mount_dir" --uuid "$uuid" --shares-backup-device
python3 deploy/drive-registry.py list | python3 -c 'import json,sys; r=json.load(sys.stdin); assert set(r["volumes"])=={"primary","test-secondary"}'
install -m 0644 /dev/null /etc/systemd/system/jadro-core.service.d/20-jadro-drive.conf
printf '[Service]\nUnsetEnvironment=JADRO_DRIVE_MOUNT JADRO_DRIVE_UUID\nEnvironment=JADRO_DRIVE_VOLUMES_FILE=/etc/jadro/drive-volumes.json\nEnvironment=JADRO_DRIVE_UPLOAD_EXPIRY_SECONDS=86400\nReadWritePaths=-%s -%s\n' \
    "$drive_mount" "$mount_dir" > /etc/systemd/system/jadro-core.service.d/20-jadro-drive.conf
systemctl daemon-reload
systemctl restart jadro-core
curl -fsS --retry 10 --retry-connrefused --retry-delay 1 --cacert "$stage/ca.pem" "$base/readyz"
python3 - "$base" "$stage" "$drive_mount" "$mount_dir" <<'PY'
import hashlib
import json
import os
import pwd
import ssl
import subprocess
import sys
import urllib.error
import urllib.request
from pathlib import Path

base, stage, primary, secondary = sys.argv[1:]
tls = ssl.create_default_context(cafile=str(Path(stage) / "ca.pem"))
token = None

def request(path, data=None, volume=None, status=200):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if volume:
        headers["Jadro-Drive-Volume"] = volume
    body = json.dumps(data).encode() if data is not None else None
    try:
        with urllib.request.urlopen(urllib.request.Request(base + path, body, headers),
                                    context=tls, timeout=5) as response:
            assert response.status == status
            content = response.read()
            return json.loads(content) if content else None
    except urllib.error.HTTPError as error:
        assert error.code == status, error

# Reuse the operator fixture independently of its first session.
token = Path("/etc/jadro/core/admin-token").read_text().strip()
credentials = {"username": "volume-test", "password": __import__("secrets").token_urlsafe(24)}
request("/v1/operators", credentials | {"role": "member"}, status=201)
token = None
session = request("/v1/session", credentials)
token = session["token"]
volumes = request("/v1/drive/volumes")
assert volumes["default"] == "primary"
assert all(volume["available"] for volume in volumes["items"]), volumes
assert volumes["available_bytes"] > 0
request("/v1/drive/directories", {"path": "secondary-only"}, volume="test-secondary", status=201)
assert request("/v1/drive/entries", volume="test-secondary")["items"][0]["name"] == "secondary-only"
assert request("/v1/drive/entries")["items"] == []
request("/v1/drive/entries", volume="unknown", status=404)

owner = pwd.getpwnam("jadro-core")
source_file = Path(primary, "users", session["operator_id"], "files", "copy-fixture")
payload = b"independent volume migration fixture"
source_file.write_bytes(payload)
os.chown(source_file, owner.pw_uid, owner.pw_gid)
destination = Path(secondary, "users", session["operator_id"], "files")
move = {"source": {"volume": "primary", "path": "copy-fixture"},
        "destination": {"volume": "test-secondary", "path": "copied-fixture"},
        "operation": "copy"}
copied = request("/v1/drive/migrations", move, status=201)
assert copied == {"bytes": len(payload), "sha256": hashlib.sha256(payload).hexdigest(), "source_recycle_id": None}
assert (destination / "copied-fixture").read_bytes() == payload
move["operation"] = "move"
request("/v1/drive/migrations", move, status=409)
assert source_file.read_bytes() == payload
move["destination"]["path"] = "moved-fixture"
migrated = request("/v1/drive/migrations", move, status=201)
assert migrated["sha256"] == copied["sha256"] and migrated["source_recycle_id"]
assert not source_file.exists() and (destination / "moved-fixture").read_bytes() == payload
assert request("/v1/drive/trash")["items"][0]["id"] == migrated["source_recycle_id"]
def core_pid():
    return subprocess.check_output(["systemctl", "show", "--property", "MainPID", "--value", "jadro-core"]).strip()

pid = core_pid()
source = subprocess.check_output(["findmnt", "--mountpoint", secondary, "-no", "SOURCE"], text=True).strip()
with open(source, "rb", buffering=0):
    subprocess.run(["umount", secondary], check=True)
    assert request("/readyz")["status"] == "ready"
    with urllib.request.urlopen(urllib.request.Request(base + "/v1/backups/destination", headers={
            "Authorization": "Bearer " + Path("/etc/jadro/core/admin-token").read_text().strip()}),
            context=tls, timeout=5) as response:
        backup_destination = json.load(response)
    assert backup_destination["state"] == "unavailable" and backup_destination["capacity_bytes"] is None

    assert core_pid() == pid
    request("/v1/drive/directories", {"path": "fallback"}, volume="test-secondary", status=503)
    assert not (Path(secondary) / "users").exists()
    assert request("/v1/drive/entries")["items"] == []
    subprocess.run(["mount", source, secondary], check=True)
    request("/v1/drive/directories", {"path": "reattached"}, volume="test-secondary", status=201)
    assert core_pid() == pid

size = 257 * 1024 * 1024
large_source = source_file.with_name("background-source")
with large_source.open("wb") as file:
    file.truncate(size)
os.chown(large_source, owner.pw_uid, owner.pw_gid)
copy_spec = {
    "source": {"volume": "primary", "path": large_source.name},
    "destination": {"volume": "test-secondary", "path": "background-target"},
}
import time
def wait_copy(job, expected):
    for _ in range(90):
        result = request("/v1/drive/copy-jobs/" + job["id"])
        if result["state"] in ("succeeded", "failed", "interrupted", "cancelled"):
            assert result["state"] == expected, result
            return result
        time.sleep(1)
    raise AssertionError("Drive copy did not reach a terminal state")

job = request("/v1/drive/copy-jobs", copy_spec, status=202)
completed = wait_copy(job, "succeeded")
assert completed["bytes_copied"] == size
result_path = destination / "background-target"
with result_path.open("rb") as file:
    assert hashlib.file_digest(file, "sha256").hexdigest() == completed["sha256"]
assert large_source.stat().st_size == size
conflict = wait_copy(request("/v1/drive/copy-jobs", copy_spec, status=202), "failed")
assert conflict["error_status"] == 409 and conflict["bytes_copied"] == 0
assert result_path.stat().st_size == size
result_path.rename(result_path.with_name("preserved-target"))
retry = request("/v1/drive/copy-jobs/" + conflict["id"] + "/retry", {}, status=202)
assert wait_copy(retry, "succeeded")["sha256"] == completed["sha256"]
result_path.unlink()
move_spec = copy_spec | {"operation": "move", "destination": {"volume": "test-secondary", "path": "background-moved"}}
moved = wait_copy(request("/v1/drive/transfer-jobs", move_spec, status=202), "succeeded")
assert moved["sha256"] == completed["sha256"] and moved["operation"] == "move"
assert moved["source_recycle_id"] == moved["id"]
assert not large_source.exists()
recycled = request("/v1/drive/trash")["items"]
assert any(item["id"] == moved["source_recycle_id"] and item["path"] == large_source.name for item in recycled)
with (destination / "background-moved").open("rb") as file:
    assert hashlib.file_digest(file, "sha256").hexdigest() == moved["sha256"]

tree = source_file.with_name("tree-source")
for suffix in ("", "/nested", "/nested/empty", "/other"):
    request("/v1/drive/directories", {"path": tree.name + suffix}, status=201)
(tree / "nested" / "payload").write_bytes(payload)
os.chown(tree / "nested" / "payload", owner.pw_uid, owner.pw_gid)
tree_spec = {
    "kind": "directory",
    "source": {"volume": "primary", "path": tree.name},
    "destination": {"volume": "test-secondary", "path": "tree-target"},
}
copy_tree = wait_copy(request("/v1/drive/transfer-jobs", tree_spec, status=202), "succeeded")
assert copy_tree["kind"] == "directory" and copy_tree["bytes_copied"] == len(payload)
assert (destination / "tree-target/nested/payload").read_bytes() == payload
assert (destination / "tree-target/nested/empty").is_dir()
assert wait_copy(request("/v1/drive/transfer-jobs", tree_spec, status=202), "failed")["error_status"] == 409
move_tree_spec = tree_spec | {"operation": "move", "destination": {"volume": "test-secondary", "path": "tree-moved"}}
moved_tree = wait_copy(request("/v1/drive/transfer-jobs", move_tree_spec, status=202), "succeeded")
assert moved_tree["sha256"] == copy_tree["sha256"] and not tree.exists()
request("/v1/drive/trash/" + moved_tree["source_recycle_id"] + "/restore", {}, status=204)
assert (tree / "nested/payload").read_bytes() == payload

request("/v1/drive/directories", {"path": "purge-fixture"}, status=201)
purge_path = source_file.parent / "purge-fixture" / "data"
purge_path.write_bytes(payload)
os.chown(purge_path, owner.pw_uid, owner.pw_gid)
discarded = request("/v1/drive/trash", {"path": "purge-fixture"}, status=201)
discarded_id = discarded["id"]
details = next(item for item in request("/v1/drive/trash")["items"] if item["id"] == discarded_id)
assert details["size_bytes"] == len(payload) and details["deleted_at"] > 0
request("/v1/drive/trash/purge", {"ids": [discarded_id], "confirm": False}, status=400)
wrong_volume = request("/v1/drive/trash/purge", {"ids": [discarded_id], "confirm": True}, volume="test-secondary")
assert wrong_volume["items"] == [{"id": discarded_id, "status": 404}]
purged = request("/v1/drive/trash/purge", {"ids": [discarded_id], "confirm": True})
assert purged["items"] == [{"id": discarded_id, "status": 204}]
request("/v1/drive/trash/" + discarded_id + "/restore", {}, status=404)
assert all(item["id"] != discarded_id for item in request("/v1/drive/trash")["items"])
(tree / "alias").symlink_to(tree / "nested/payload")
bad_tree_spec = tree_spec | {"destination": {"volume": "test-secondary", "path": "tree-rejected"}}
assert wait_copy(request("/v1/drive/transfer-jobs", bad_tree_spec, status=202), "failed")["error_status"] == 403
assert not (destination / "tree-rejected").exists()

# Exercise opted-in cleanup without altering the runner's clock.
old_upload = request("/v1/drive/uploads", {"path": "expired-fixture", "size": 10}, status=201)
active_upload = request("/v1/drive/uploads", {"path": "active-fixture", "size": 10}, status=201)
staged = source_file.parent.parent / "uploads"
old = time.time() - 2 * 86400
for extension in ("data", "json"):
    os.utime(staged / (old_upload["id"] + "." + extension), (old, old))
# One recently used part preserves the upload even with older metadata.
os.utime(staged / (active_upload["id"] + ".json"), (old, old))
request("/v1/drive/uploads", {"path": "cleanup-trigger", "size": 10}, status=201)
request("/v1/drive/uploads/" + old_upload["id"], status=404)
assert not (staged / (old_upload["id"] + ".data")).exists()
assert request("/v1/drive/uploads/" + active_upload["id"])["size"] == 10

# Apply a restrictive registry after completing unrestricted compatibility checks.
primary_actor = session["operator_id"]
token = Path("/etc/jadro/core/admin-token").read_text().strip()
denied = {"username": "volume-denied", "password": __import__("secrets").token_urlsafe(24)}
request("/v1/operators", denied | {"role": "member"}, status=201)
config_path = Path("/etc/jadro/drive-volumes.json")
registry = json.loads(config_path.read_text())
cap = 1024**3
registry["volumes"]["test-secondary"]["operators"] = [primary_actor]
registry["volumes"]["test-secondary"]["quota_bytes"] = cap
registry["operator_defaults"] = {primary_actor: "test-secondary"}
registry["volumes"]["primary"]["trash_retention_days"] = 1
token = session["token"]
trash_root = source_file.parent.parent / "trash"
fixtures = {}
for name, deleted_at in (("retention-expired", int(time.time()) - 172800),
                         ("retention-fresh", int(time.time())), ("retention-legacy", None)):
    path = source_file.parent / name
    path.write_bytes(payload)
    os.chown(path, owner.pw_uid, owner.pw_gid)
    entry = request("/v1/drive/trash", {"path": name}, status=201)
    fixtures[name] = entry["id"]
    meta = trash_root / (entry["id"] + ".json")
    saved = json.loads(meta.read_text())
    if deleted_at is None:
        saved.pop("deleted_at")
    else:
        saved["deleted_at"] = deleted_at
    meta.write_text(json.dumps(saved))

config_path.write_text(json.dumps(registry))
subprocess.run(["systemctl", "restart", "jadro-core"], check=True)
for _ in range(20):
    try:
        if request("/readyz")["status"] == "ready":
            break
    except urllib.error.URLError:
        time.sleep(.25)
else:
    raise AssertionError("Core did not restart")
token = session["token"]
views = request("/v1/drive/volumes")
assert views["default"] == "test-secondary"
assert next(v for v in views["items"] if v["id"] == "test-secondary")["quota_bytes"] == cap
assert request("/v1/drive/usage")["quota_bytes"] == cap
assert next(v for v in views["items"] if v["id"] == "primary")["trash_retention_days"] == 1
expired_data = trash_root / (fixtures["retention-expired"] + ".data")
expired_meta = trash_root / (fixtures["retention-expired"] + ".json")
for _ in range(40):
    if not expired_data.exists() and not expired_meta.exists():
        break
    time.sleep(.25)
else:
    raise AssertionError("Opted-in retention did not purge the expired entry")
for kept in ("retention-fresh", "retention-legacy"):
    assert (trash_root / (fixtures[kept] + ".data")).exists()

request("/v1/drive/uploads", {"path": "over-volume-quota", "size": cap}, status=507)
token = None
token = request("/v1/session", denied)["token"]
views = request("/v1/drive/volumes")
assert views["default"] == "primary" and [v["id"] for v in views["items"]] == ["primary"]
request("/v1/drive/entries", volume="test-secondary", status=403)
request("/v1/drive/transfer-jobs", copy_spec, status=403)

reader_token = token
share_id = "62a578ee-0bd1-4f81-8041-3bae236549b3"
group_id = "ba574183-05ea-4976-a193-e41bff830a01"
token = Path("/etc/jadro/core/admin-token").read_text().strip()
writer_credentials = {"username": "share-writer", "password": __import__("secrets").token_urlsafe(24)}
writer = request("/v1/operators", writer_credentials | {"role": "member"}, status=201)
token = None
writer_token = request("/v1/session", writer_credentials)["token"]
reader = request("/v1/session", denied)["operator_id"]
registry["shared_groups"] = {group_id: [writer["id"]]}
registry["shared_workspaces"] = {share_id: {"name": "Synthetic", "volume": "primary", "owner": primary_actor,
     "quota_bytes": 128, "users": {reader: "read"}, "groups": {group_id: "write"}}}
def apply_shares():
    config_path.write_text(json.dumps(registry))
    subprocess.run(["systemctl", "restart", "jadro-core"], check=True)
    for _ in range(20):
        try:
            if request("/readyz")["status"] == "ready":
                return
        except urllib.error.URLError:
            time.sleep(.25)
    raise AssertionError("Core did not restart")
def share_file(data, expected):
    req = urllib.request.Request(base + share_path + "/files?path=nested/file.txt", data=data,
        headers={"Authorization": "Bearer " + token, "Content-Type": "application/octet-stream"})
    try:
        with urllib.request.urlopen(req, context=tls, timeout=5) as response:
            assert response.status == expected
    except urllib.error.HTTPError as error:
        assert error.code == expected, error
share_path = "/v1/drive/shared/" + share_id
apply_shares()
token = reader_token
assert request("/v1/drive/shared")["items"][0]["access"] == "read"
request(share_path + "/directories", {"path": "nested"}, status=403)
share_file(b"read-only writer", 403)
token = writer_token
assert request("/v1/drive/shared")["items"][0]["access"] == "write"
request(share_path + "/directories", {"path": "nested"}, status=201)
share_file(b"x" * 129, 507)
share_file(b"synthetic shared data", 201)
share_file(b"overwrite", 409)
token = reader_token
assert request(share_path + "/entries?path=nested")["items"][0]["name"] == "file.txt"
with urllib.request.urlopen(urllib.request.Request(base + share_path + "/files?path=nested/file.txt",
    headers={"Authorization": "Bearer " + token}), context=tls, timeout=5) as response:
    assert response.read() == b"synthetic shared data"
request(share_path + "/entries?path=../private", status=400)

request(share_path + "/uploads", {"path": "nested/resume.txt", "size": 9}, status=403)
token = writer_token
upload = request(share_path + "/uploads", {"path": "nested/resume.txt", "size": 9}, status=201)
upload_url = share_path + "/uploads/" + upload["id"]
request("/v1/drive/uploads/" + upload["id"], status=404)
token = session["token"]
request(upload_url, status=404)
assert request(share_path + "/uploads")["items"] == []
token = writer_token
def put_chunk(data, offset):
    chunk = urllib.request.Request(base + upload_url + "/bytes", data=data, method="PATCH",
        headers={"Authorization": "Bearer " + token, "Upload-Offset": str(offset),
                 "Content-Type": "application/octet-stream"})
    with urllib.request.urlopen(chunk, context=tls, timeout=5) as response:
        assert response.status == 204
        assert int(response.headers["Upload-Offset"]) == offset + len(data)
put_chunk(b"resume", 0)
assert request(upload_url)["offset"] == 6
put_chunk(b"123", 6)
checksum = hashlib.sha256(b"resume123").hexdigest()
done = urllib.request.Request(base + upload_url + "/complete", data=b"", method="POST",
    headers={"Authorization": "Bearer " + token, "Jadro-File-SHA256": checksum})
with urllib.request.urlopen(done, context=tls, timeout=5) as response:
    assert response.status == 201 and response.headers["Jadro-File-SHA256"] == checksum
request(share_path + "/copy", {"source": "nested/resume.txt", "destination": "nested/copied.txt"}, status=201)
request(share_path + "/move", {"source": "nested/copied.txt", "destination": "nested/moved.txt"}, status=204)
trash = request(share_path + "/trash", {"path": "nested/moved.txt"}, status=201)
request(share_path + "/trash/" + trash["id"] + "/restore", {}, status=204)
request(share_path + "/copy", {"source":"nested/moved.txt","destination":"nested/purge-fixture.txt"}, status=201)
purged_id = request(share_path + "/trash", {"path":"nested/purge-fixture.txt"}, status=201)["id"]
purge_path = share_path + "/trash/purge"
selection = {"ids":[purged_id],"confirm":True}
request(purge_path, selection, status=403)
token = reader_token
request(purge_path, selection, status=403)
token = session["token"]
request(purge_path, selection | {"confirm":False}, status=400)
assert request(purge_path, selection) == {"items":[{"id":purged_id,"status":204}]}
assert request(purge_path, selection) == {"items":[{"id":purged_id,"status":404}]}
request(share_path + "/trash/" + purged_id + "/restore", {}, status=404)

token = reader_token
assert request(share_path + "/preview?path=nested/moved.txt")["text"] == "resume123"
assert len(request(share_path + "/search?contains=moved")["items"]) == 1
part = urllib.request.Request(base + share_path + "/files?path=nested/resume.txt&sha256=true",
    headers={"Authorization": "Bearer " + token, "Range": "bytes=6-8"})
with urllib.request.urlopen(part, context=tls, timeout=5) as response:
    assert response.status == 206 and response.read() == b"123"
    assert response.headers["Jadro-File-SHA256"] == checksum
request(share_path + "/thumbnail?path=nested/resume.txt", status=415)

shared_copy = {"workspace": share_id,
   "source": {"volume": "primary", "path": "nested/resume.txt"},
   "destination": {"volume": "primary", "path": "nested/background.txt"}}
request("/v1/drive/transfer-jobs", shared_copy, status=403)
token = writer_token
job = request("/v1/drive/transfer-jobs", shared_copy, status=202)
assert wait_copy(job, "succeeded")["workspace"] == share_id
assert wait_copy(job, "succeeded")["sha256"] == checksum
directory_copy = {"workspace": share_id, "kind":"directory",
   "source": {"volume":"primary","path":"nested"},
   "destination": {"volume":"primary","path":"cloned"}}
tree_job = request("/v1/drive/transfer-jobs", directory_copy, status=202)
assert wait_copy(tree_job, "succeeded")["bytes_copied"] > 0
assert request(share_path + "/preview?path=cloned/background.txt")["text"] == "resume123"
request("/v1/drive/entries?path=cloned", status=404)
token = reader_token
assert request("/v1/drive/entries")["items"] == []
registry["shared_workspaces"][share_id]["users"] = {}
config_path.write_text(json.dumps(registry))
reload_path = "/v1/drive/shared/policy/reload"
request(reload_path, {}, status=403)
before_reload = core_pid()
token = Path("/etc/jadro/core/admin-token").read_text().strip()
request(reload_path, {}, status=204)
assert core_pid() == before_reload
token = reader_token
assert request("/v1/drive/shared")["items"] == []
request(share_path + "/entries", status=404)
registry["shared_workspaces"][share_id]["quota_bytes"] = 129
config_path.write_text(json.dumps(registry))
token = Path("/etc/jadro/core/admin-token").read_text().strip()
request(reload_path, {}, status=409)
registry["shared_workspaces"][share_id]["quota_bytes"] = 128
config_path.write_text(json.dumps(registry))
assert before_reload == core_pid()
assert any(row["action"] == "drive.shared.policy.updated" for row in request("/v1/audit?order=desc&limit=20")["items"])
assert any(row["action"] == "drive.shared.purge_requested" and row["target"].endswith("/"+purged_id) for row in request("/v1/audit?order=desc&limit=40")["items"])
registry["shared_groups"][group_id] = []
config_path.write_text(json.dumps(registry))
request(reload_path, {}, status=204)
token = writer_token
request("/v1/drive/copy-jobs/" + job["id"], status=404)
assert all(item["id"] != job["id"] for item in request("/v1/drive/copy-jobs"))
request("/v1/drive/transfer-jobs", shared_copy, status=404)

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
