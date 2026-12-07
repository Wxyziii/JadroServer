"""Edit the host-owned Drive registry without mounting, formatting or deleting filesystems."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
import subprocess
import uuid

from provision import atomic, verified_mount

REGISTRY = Path("/etc/jadro/drive-volumes.json")
DATABASE = Path("/var/lib/jadro-core/core.db")
MAINTENANCE = Path("/var/lib/jadro-maintenance")


def read_registry():
    with os.fdopen(os.open(REGISTRY, os.O_RDONLY | os.O_NOFOLLOW), "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
            raise RuntimeError("registry must be a root-owned file without group or public writes")
        data = stream.read(65537)
    if len(data) > 65536:
        raise RuntimeError("registry exceeds the Core size limit")
    value = json.loads(data)
    if not isinstance(value, dict) or not isinstance(value.get("volumes"), dict):
        raise RuntimeError("invalid Drive registry")
    if value.get("default") not in value["volumes"]:
        raise RuntimeError("registry has no default volume")
    return value, data


def volume_id(value):
    if not re.fullmatch(r"[a-z0-9-]{1,48}", value):
        raise argparse.ArgumentTypeError("invalid volume ID")
    return value


def register(registry, args):
    volumes = registry["volumes"]
    if len(volumes) >= 32 or args.id in volumes:
        raise RuntimeError("volume ID already allocated or registry is full")
    if not args.name.strip() or len(args.name.encode()) > 100:
        raise RuntimeError("invalid display name")
    with sqlite3.connect(f"{DATABASE.as_uri()}?mode=ro", uri=True) as db:
        already_used = db.execute(
            "SELECT 1 FROM drive_copy_jobs WHERE source_volume=? OR destination_volume=? LIMIT 1",
            (args.id, args.id),
        ).fetchone()
    if already_used:
        raise RuntimeError("volume ID still appears in transfer history")
    expected = str(uuid.UUID(args.uuid))
    root = args.mount
    if not root.is_absolute() or root.resolve(strict=True) != root:
        raise RuntimeError("mount must be a canonical absolute path")
    for entry in volumes.values():
        existing = Path(entry["root"]["path"])
        if root == existing or root.is_relative_to(existing) or existing.is_relative_to(root):
            raise RuntimeError("mount overlaps a configured volume")
        if expected == str(uuid.UUID(entry["root"]["uuid"])):
            raise RuntimeError("filesystem UUID is already registered")
    verified_mount(root, expected)
    users = root / "users"
    info = users.lstat()
    if not stat.S_ISDIR(info.st_mode) or info.st_dev != root.stat().st_dev:
        raise RuntimeError("mount requires an existing native users directory")
    if subprocess.run(["runuser", "-u", "jadro-core", "--", "test", "-w", str(users)],
                      check=False).returncode != 0:
        raise RuntimeError("Core cannot write the approved users directory")
    volumes[args.id] = {
        "name": args.name,
        "shares_backup_device": args.shares_backup_device,
        "root": {"path": str(root), "uuid": expected},
    }


def ensure_idle(volume):
    state = subprocess.check_output(
        ["systemctl", "show", "--property=ActiveState", "--value", "jadro-core.service"],
        text=True,
    ).strip()
    if state != "inactive":
        raise RuntimeError("stop the Core service before unregistering a volume")
    with sqlite3.connect(f"{DATABASE.as_uri()}?mode=ro", uri=True) as db:
        pending = db.execute(
            """SELECT 1 FROM drive_copy_jobs
               WHERE state IN ('queued','running','publishing','interrupted')
               AND (source_volume=? OR destination_volume=?) LIMIT 1""",
            (volume, volume),
        ).fetchone()
    if pending:
        raise RuntimeError("volume still has pending or unreconciled transfers")


def unregister(registry, args):
    if args.confirm_remove != args.id:
        raise RuntimeError("confirmation must match the volume ID")
    if args.id not in registry["volumes"]:
        raise RuntimeError("volume is not registered")
    if args.id == registry["default"] or args.id in registry.get("operator_defaults", {}).values():
        raise RuntimeError("reassign global and operator defaults before unregistering")
    if any(share["volume"] == args.id for share in registry.get("shared_workspaces", {}).values()):
        raise RuntimeError("reassign or remove shared workspaces before unregistering")
    ensure_idle(args.id)
    del registry["volumes"][args.id]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("list")
    add = sub.add_parser("register")
    add.add_argument("id", type=volume_id)
    add.add_argument("--name", required=True)
    add.add_argument("--mount", type=Path, required=True)
    add.add_argument("--uuid", required=True)
    add.add_argument("--shares-backup-device", action="store_true")
    remove = sub.add_parser("unregister")
    remove.add_argument("id", type=volume_id)
    remove.add_argument("--confirm-remove", type=volume_id, required=True)
    args = parser.parse_args()
    if os.geteuid() != 0:
        parser.error("requires a local host administrator")
    try:
        with os.fdopen(os.open("/run/lock/jadro-drive-registry.lock",
                              os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600), "rb+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            registry, previous = read_registry()
            if args.command == "list":
                print(json.dumps({"default": registry["default"], "volumes": list(registry["volumes"])}))
                return
            if args.command == "register":
                register(registry, args)
            else:
                unregister(registry, args)
            data = (json.dumps(registry, indent=2) + "\n").encode()
            if len(data) > 65536:
                raise RuntimeError("updated registry exceeds the Core size limit")
            MAINTENANCE.mkdir(mode=0o700, exist_ok=True)
            receipt = MAINTENANCE / f"drive-registry-{uuid.uuid4()}.json"
            atomic(receipt, previous)
            atomic(REGISTRY, data, mode=0o640, group="jadro-core", replace=True)
            directory = os.open(REGISTRY.parent, os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
            print(f"Registry updated. Prior configuration saved at {receipt}.")
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, sqlite3.Error) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
