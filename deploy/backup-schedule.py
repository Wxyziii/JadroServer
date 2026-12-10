#!/usr/bin/env python3
"""Apply a typed calendar request to the single Jadro backup timer."""

import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile

REQUEST = Path("/var/lib/jadro-backup-requests/schedule.json")
STATUS = Path("/var/lib/jadro-backup-status/schedule.json")
DROPIN = Path("/etc/systemd/system/jadro-backup.timer.d/50-jadro-schedule.conf")
TIMER = "jadro-backup.timer"
STAMP = b"# Managed by JadroServer backup schedule\n"
WEEKDAYS = ("Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat")


def checked_policy(document):
    if not isinstance(document, dict) or set(document) != {"policy"}:
        raise ValueError("Expected one schedule policy")
    policy = document["policy"]
    if policy is None:
        return None
    if not isinstance(policy, dict) or set(policy) != {"hour_utc", "minute_utc", "weekdays"}:
        raise ValueError("Invalid schedule fields")
    hour, minute, days = policy["hour_utc"], policy["minute_utc"], policy["weekdays"]
    if type(hour) is not int or not 0 <= hour < 24 or type(minute) is not int or not 0 <= minute < 60:
        raise ValueError("Invalid UTC time")
    if not isinstance(days, list) or not 1 <= len(days) <= 7:
        raise ValueError("Invalid weekday count")
    if any(type(day) is not int or not 0 <= day < 7 for day in days) or len(set(days)) != len(days):
        raise ValueError("Invalid weekday selection")
    return {"hour_utc": hour, "minute_utc": minute, "weekdays": sorted(days)}


def timer_override(policy):
    if policy is None:
        return None
    days = ",".join(WEEKDAYS[day] for day in policy["weekdays"])
    hour, minute = policy["hour_utc"], policy["minute_utc"]
    return STAMP + f"[Timer]\nOnCalendar=\nOnCalendar={days} *-*-* {hour:02d}:{minute:02d}:00 UTC\n".encode()


def read_request():
    import pwd

    try:
        fd = os.open(REQUEST, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return False, None
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_mode & 0o022
                or info.st_uid != pwd.getpwnam("jadro-core").pw_uid):
            raise ValueError("Unsafe backup schedule request")
        raw = source.read(513)
    if len(raw) > 512:
        raise ValueError("Backup schedule request exceeds its limit")
    return True, checked_policy(json.loads(raw))


def atomic_replace(path, content, mode, group=0):
    if content is None:
        path.unlink(missing_ok=True)
    else:
        fd, pending = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
        try:
            with os.fdopen(fd, "wb") as target:
                os.fchmod(target.fileno(), mode)
                os.fchown(target.fileno(), 0, group)
                target.write(content)
                target.flush()
                os.fsync(target.fileno())
            os.replace(pending, path)
        finally:
            Path(pending).unlink(missing_ok=True)
    fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def systemctl(*args):
    subprocess.run(["/usr/bin/systemctl", *args], check=True, timeout=20)


def existing_override():
    try:
        info = DROPIN.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022 or info.st_size > 512:
        raise ValueError("Existing backup timer override is unsafe")
    content = DROPIN.read_bytes()
    if not content.startswith(STAMP):
        raise ValueError("Existing backup timer override is not managed by JadroServer")
    return content


def apply(policy):
    import grp

    expected = timer_override(policy)
    old = existing_override()
    systemctl("is-active", "--quiet", TIMER)
    if old != expected:
        atomic_replace(DROPIN, expected, 0o644)
        try:
            systemctl("daemon-reload")
            systemctl("try-restart", TIMER)
            systemctl("is-active", "--quiet", TIMER)
        except (subprocess.SubprocessError, OSError):
            atomic_replace(DROPIN, old, 0o644)
            systemctl("daemon-reload")
            systemctl("restart", TIMER)
            raise
    record = json.dumps({"policy": policy}, separators=(",", ":")).encode()
    atomic_replace(STATUS, record, 0o640, grp.getgrnam("jadro-core").gr_gid)


def main():
    for _ in range(4):
        available, policy = read_request()
        if not available:
            return
        apply(policy)
        if read_request() == (available, policy):
            return
    raise RuntimeError("Backup schedule requests did not settle")


if __name__ == "__main__":
    main()
