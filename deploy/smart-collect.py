"""Collect read-only SMART telemetry from root-approved block devices."""
import json
import logging
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time

ALLOWLIST = Path("/etc/jadro/smart-devices.json")
RUNTIME = Path("/run/jadro-smart")


def devices():
    raw = ALLOWLIST.read_bytes()
    if len(raw) > 8192:
        raise ValueError("SMART allowlist exceeds size limit")
    entries = json.loads(raw)
    if not isinstance(entries, dict) or len(entries) > 8:
        raise ValueError("expected up to eight named SMART devices")
    for label, name in entries.items():
        if not re.fullmatch(r"[a-z][a-z0-9-]{0,31}", label) or not isinstance(name, str):
            raise ValueError("invalid SMART label")
        path = Path(name)
        if path.parent != Path("/dev/disk/by-id"):
            raise ValueError("expected a /dev/disk/by-id path")
        yield label, path


def positive_number(value):
    if type(value) is int and 0 <= value <= 2**64 - 1:
        return value
    return None


def extract(label, data):
    health = data.get("smart_status", {}).get("passed")
    if type(health) is not bool:
        return None
    temperature = data.get("temperature", {}).get("current")
    nvme = data.get("nvme_smart_health_information_log", {})
    return {
        "label": label,
        "passed": health,
        "temperature_celsius": temperature if type(temperature) is int and -100 <= temperature <= 250 else None,
        "power_on_hours": positive_number(data.get("power_on_time", {}).get("hours")),
        "media_errors": positive_number(nvme.get("media_errors")),
    }


def collect(label, path):
    device = path.resolve(strict=True)
    if device.parent != Path("/dev") or not stat.S_ISBLK(device.stat().st_mode):
        raise ValueError("configured SMART path does not identify a local block device")
    result = subprocess.run(
        ["/usr/sbin/smartctl", "--json", "--health", "--attributes", "--nocheck=standby", str(device)],
        stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=8,
        check=False,
    )
    # SMART health and historical-error bits are reportable when reads succeeded.
    if result.returncode < 0 or result.returncode & 0b111 or len(result.stdout) > 1_000_000:
        return None
    return extract(label, json.loads(result.stdout))


def main():
    results = []
    for label, path in devices():
        try:
            result = collect(label, path)
        except (OSError, ValueError, subprocess.TimeoutExpired):
            logging.warning("SMART unavailable for configured label %s", label)
            continue
        if result is not None:
            results.append(result)
    fd, staging = tempfile.mkstemp(dir=RUNTIME)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            json.dump({"observed_at": int(time.time()), "disks": results}, output)
            output.flush()
            os.fchmod(output.fileno(), 0o640)
            os.fsync(output.fileno())
        os.replace(staging, RUNTIME / "snapshot.json")
    finally:
        Path(staging).unlink(missing_ok=True)


if __name__ == "__main__":
    main()
