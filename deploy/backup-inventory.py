#!/usr/bin/env python3
"""Publish a bounded, path-free snapshot inventory for the Core API."""
import datetime
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import stat
import tempfile
import time


def backup_id(lines):
    """Accept one Restic backup summary, including older short snapshot IDs."""
    result = None
    for line in lines:
        message = json.loads(line)
        if message.get("message_type") != "summary":
            continue
        value = message.get("snapshot_id")
        if result is not None or not isinstance(value, str) or not re.fullmatch(
            r"[0-9a-f]{8}(?:[0-9a-f]{56})?", value
        ):
            raise ValueError("Invalid Restic backup summary")
        result = value
    if result is None:
        raise ValueError("Missing Restic backup summary")
    return result


def publish(mount, status_dir, retention):
    with subprocess.Popen(
        ["restic", "snapshots", "--json", "--tag", "jadro", "--latest", "64"],
        stdout=subprocess.PIPE,
    ) as command:
        bound = 4 * 1024 * 1024
        data = command.stdout.read(bound + 1)
        if len(data) > bound:
            command.kill()
            raise ValueError("Restic snapshot metadata exceeds limit")
        if command.wait():
            raise RuntimeError("Restic snapshot listing failed")
    entries = []
    for entry in json.loads(data):
        snapshot = entry["id"]
        if not re.fullmatch(r"[0-9a-f]{64}", snapshot):
            raise ValueError("Restic returned an invalid snapshot identifier")
        captured = int(datetime.datetime.fromisoformat(entry["time"]).timestamp())
        entries.append({"id": snapshot, "created_at": captured})
    entries.sort(key=lambda item: (item["created_at"], item["id"]), reverse=True)
    space = shutil.disk_usage(mount)
    record = {
        "observed_at": int(time.time()),
        "capacity_bytes": space.total,
        "available_bytes": space.free,
        "low_capacity": space.free < max(space.total // 10, 1024 ** 3),
        "retention": dict(zip(("daily", "weekly", "monthly"), retention, strict=True)),
        "snapshots": entries[:64],
    }
    write_record(status_dir, "inventory.json", record)


def append_history(status_dir):
    directory = Path(status_dir)
    with (directory / "latest.json").open("rb") as latest:
        record = json.loads(latest.read(4096))
    if record["state"] not in ("succeeded", "failed"):
        raise ValueError("backup attempt is not finished")
    path = directory / "history.json"
    try:
        with path.open("rb") as history:
            old = json.loads(history.read(32768))["items"]
    except FileNotFoundError:
        old = []
    if not isinstance(old, list) or len(old) > 64:
        raise ValueError("invalid backup history")
    write_record(directory, path.name, {"items": [record, *old[:63]]})


def write_record(status_dir, name, record):
    import grp  # Only the Ubuntu publisher needs Unix group lookup.

    fd, filename = tempfile.mkstemp(prefix=f".{name}.", dir=status_dir)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            json.dump(record, output, separators=(",", ":"))
            output.flush()
            os.fchown(output.fileno(), -1, grp.getgrnam("jadro-core").gr_gid)
            os.fchmod(output.fileno(), 0o640)
        os.replace(filename, Path(status_dir) / name)
    finally:
        Path(filename).unlink(missing_ok=True)


def requested_retention():
    # Core can supply only three bounded integers. Never interpret it as shell input.
    try:
        fd = os.open("/var/lib/jadro-backup-requests/retention.json",
                     os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return
    with os.fdopen(fd, "rb") as policy:
        if not stat.S_ISREG(os.fstat(policy.fileno()).st_mode):
            raise ValueError("retention policy must be a regular file")
        data = policy.read(513)
    if len(data) > 512:
        raise ValueError("retention policy exceeds size limit")
    decoded = json.loads(data)
    fields = ("daily", "weekly", "monthly")
    if not isinstance(decoded, dict) or decoded.keys() != set(fields):
        raise ValueError("invalid retention policy fields")
    values = [decoded[key] for key in fields]
    if any(type(value) is not int or not 1 <= value <= 99 for value in values):
        raise ValueError("invalid retention counts")
    print(*values)


if __name__ == "__main__":
    if sys.argv[1] == "backup-id":
        print(backup_id(sys.stdin.buffer))
    elif sys.argv[1] == "append-history":
        append_history(sys.argv[2])
    elif sys.argv[1] == "requested-retention":
        requested_retention()
    else:
        publish(sys.argv[1], sys.argv[2], tuple(map(int, sys.argv[3:])))
