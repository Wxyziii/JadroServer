#!/usr/bin/env python3
"""Configure an encrypted Restic repository on an explicitly approved mounted disk."""
import argparse
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile

from provision import ETC, assert_ubuntu, atomic, output, run, verified_mount

PASSWORD = Path("/etc/jadro-backup-password")
CONFIG = ETC / "backup.env"
INCLUDES = ETC / "backup-paths.txt"


def ensure_file(path, expected):
    if os.path.lexists(path):
        if path.is_symlink() or not path.is_file() or path.read_bytes() != expected:
            raise RuntimeError(f"existing {path} differs. Review and preserve the current backup policy.")
    else:
        atomic(path, expected)


def prepare(args):
    if not re.fullmatch(r"/srv/[A-Za-z0-9._/-]+", args.mount):
        raise RuntimeError("invalid mount path")
    if not re.fullmatch(r"[0-9a-fA-F-]+", args.uuid):
        raise RuntimeError("invalid mount UUID")
    mount = Path(args.mount)
    verified_mount(mount, args.uuid)
    directory = os.open(mount, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        verified_mount(mount, args.uuid)
        current, pinned = mount.stat(), os.fstat(directory)
        if (current.st_dev, current.st_ino) != (pinned.st_dev, pinned.st_ino):
            raise RuntimeError("backup mount changed during verification")
        prepare_repository(args, mount, Path(f"/proc/{os.getpid()}/fd/{directory}"))
    finally:
        os.close(directory)


def prepare_repository(args, mount, handle):
    repo = handle / "restic"
    if repo.is_symlink() or (repo.exists() and not repo.is_dir()):
        raise RuntimeError("backup repository path is not a regular directory")
    if repo.exists() and (repo.stat().st_uid != 0 or repo.stat().st_mode & 0o022):
        raise RuntimeError("Restic repository must be root-owned and protected from writes by other users")
    exists = (repo / "config").is_file()
    if repo.exists() and not exists and any(repo.iterdir()):
        raise RuntimeError("non-empty Restic directory found without a repository config")
    if not exists and not args.init_empty:
        raise RuntimeError("use --init-empty only after inspecting the selected backup volume")
    if not PASSWORD.exists():
        if exists:
            raise RuntimeError("existing Restic repository needs the original private password file")
        atomic(PASSWORD, (secrets.token_hex(32) + "\n").encode())
    if PASSWORD.is_symlink() or not PASSWORD.is_file() or PASSWORD.stat().st_uid != 0:
        raise RuntimeError("Restic password file must be a root-owned regular file")
    if PASSWORD.stat().st_mode & 0o077:
        raise RuntimeError("Restic password file is accessible to other users")
    config = {
        "JADRO_BACKUP_MOUNT": str(mount),
        "JADRO_BACKUP_UUID": args.uuid,
        "JADRO_BACKUP_PATHS": str(INCLUDES),
        "RESTIC_REPOSITORY": str(mount / "restic"),
        "RESTIC_PASSWORD_FILE": str(PASSWORD),
    }
    ensure_file(CONFIG, "".join(f"{key}={value}\n" for key, value in config.items()).encode())
    if not os.path.lexists(INCLUDES):
        atomic(INCLUDES, b"/etc/jadro\n")
    if INCLUDES.is_symlink() or not INCLUDES.is_file() or INCLUDES.stat().st_uid != 0 or INCLUDES.stat().st_mode & 0o022:
        raise RuntimeError("backup selection must be a root-owned regular file protected from writes")
    env = os.environ | config | {"RESTIC_REPOSITORY": str(repo)}
    if not exists:
        repo.mkdir(mode=0o700, exist_ok=True)
        run("restic", "init", env=env)
    else:
        run("restic", "cat", "config", env=env, stdout=subprocess.DEVNULL)
    if args.verify:
        run("systemctl", "start", "jadro-backup.service")
        with tempfile.TemporaryDirectory(prefix=".jadro-restore-", dir=handle) as directory:
            target = Path(directory)
            run("restic", "restore", "latest", "--tag", "jadro", "--target", str(target),
                "--include", "/var/lib/jadro-backup/core.db", "--include", "/etc/jadro/core.env", env=env)
            recovered = target / "var/lib/jadro-backup/core.db"
            if output("sqlite3", "-readonly", str(recovered), "PRAGMA integrity_check;") != "ok":
                raise RuntimeError("restored database integrity check failed")
            if (target / "etc/jadro/core.env").read_bytes() != (ETC / "core.env").read_bytes():
                raise RuntimeError("restored Core configuration differs from current configuration")
        run("systemctl", "enable", "--now", "jadro-backup.timer")
        print("Backup and isolated restore passed. Export the private recovery password to an external safe location.")
    else:
        print("Repository verified. Use --verify for a backup and isolated restore before enabling the timer.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mount")
    parser.add_argument("uuid")
    parser.add_argument("--init-empty", action="store_true")
    parser.add_argument("--verify", action="store_true")
    os.umask(0o077)
    args = parser.parse_args()
    try:
        assert_ubuntu()
        import fcntl
        fd = os.open("/run/lock/jadro-bootstrap.lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600)
        with os.fdopen(fd, "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            prepare(args)
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"Backup provisioning stopped: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
