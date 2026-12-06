#!/usr/bin/env python3
"""Publish a bounded, path-free snapshot inventory for the Core API."""
import datetime
import grp
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time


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
    fd, filename = tempfile.mkstemp(prefix=".inventory.", dir=status_dir)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            json.dump(record, output, separators=(",", ":"))
            output.flush()
            os.fchown(output.fileno(), -1, grp.getgrnam("jadro-core").gr_gid)
            os.fchmod(output.fileno(), 0o640)
        os.replace(filename, Path(status_dir) / "inventory.json")
    finally:
        Path(filename).unlink(missing_ok=True)


if __name__ == "__main__":
    publish(sys.argv[1], sys.argv[2], tuple(map(int, sys.argv[3:])))
