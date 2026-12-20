#!/usr/bin/env bash
set -euo pipefail
if [[ "$EUID" != 0 || "${GITHUB_ACTIONS:-}" != true || "${RUNNER_ENVIRONMENT:-}" != github-hosted ]]; then
    echo "Run only on a disposable GitHub-hosted Ubuntu runner." >&2
    exit 2
fi

stage=$(mktemp -d)
mountpoint_path="$stage/test-mount"
device=
cleanup() {
    if mountpoint -q "$mountpoint_path"; then umount -- "$mountpoint_path" || return 1; fi
    if [[ -n "$device" ]]; then losetup -d "$device" || return 1; fi
    rm -f -- "$stage/disposable.img" "$stage/drive-test"
    rmdir -- "$mountpoint_path" "$stage"
}
trap cleanup EXIT
chmod 0755 "$stage"
mkdir "$mountpoint_path"
truncate -s 96M "$stage/disposable.img"
device=$(losetup --find --show "$stage/disposable.img")
[[ "$device" =~ ^/dev/loop[0-9]+$ ]]
mkfs.ext4 -q -O project,quota -E quotatype=prjquota "$device"
mount -o prjquota,nosuid,nodev,noexec -- "$device" "$mountpoint_path"
findmnt --mountpoint "$mountpoint_path" -no OPTIONS | tr , '\n' | grep -Fxq prjquota
mkdir "$mountpoint_path/first" "$mountpoint_path/second"
chmod 0777 "$mountpoint_path/first" "$mountpoint_path/second"
chattr -p 42001 +P "$mountpoint_path/first"
chattr -p 42002 +P "$mountpoint_path/second"
setquota -P 42001 0 8192 0 64 "$mountpoint_path"
setquota -P 42002 0 8192 0 64 "$mountpoint_path"

python3 - "$mountpoint_path" <<'PY'
import errno
import os
from pathlib import Path
import subprocess
import sys

mount = Path(sys.argv[1])
writer = """
import errno, os, sys
try:
    with open(sys.argv[1], 'xb') as target:
        os.posix_fallocate(target.fileno(), 0, int(sys.argv[2]))
        os.fsync(target.fileno())
except OSError as exc:
    if exc.errno == errno.EDQUOT:
        sys.exit(42)
    raise
"""
def allocate(user, name, size):
    return subprocess.Popen(["runuser", "-u", user, "--", "python3", "-c", writer,
                             str(mount / name), str(size)])
first = allocate("nobody", "first/one", 6 * 1024**2)
second = allocate("daemon", "first/two", 6 * 1024**2)
assert sorted([first.wait(timeout=15), second.wait(timeout=15)]) == [0, 42]
assert allocate("nobody", "second/other", 6 * 1024**2).wait(timeout=15) == 0
winner = next(path for path in (mount / "first").iterdir() if path.stat().st_size == 6 * 1024**2)
assert winner.stat().st_size == 6 * 1024**2
for operation in (os.rename, os.link):
    try:
        operation(winner, mount / "second/foreign")
    except OSError as exc:
        assert exc.errno == errno.EXDEV, exc
    else:
        raise AssertionError(f"{operation.__name__} crossed project boundary")
winner.unlink()
assert allocate("daemon", "first/reclaimed", 6 * 1024**2).wait(timeout=15) == 0
sparse = mount / "first/sparse"
subprocess.run(["runuser", "-u", "nobody", "--", "truncate", "-s", "64M", str(sparse)], check=True)
assert sparse.stat().st_blocks * 512 < sparse.stat().st_size
sparse.unlink()
inode_writer = '''
import errno, pathlib, sys
directory = pathlib.Path(sys.argv[1])
for number in range(96):
    try:
        (directory / f"inode-{number}").touch(exist_ok=False)
    except OSError as exc:
        if exc.errno == errno.EDQUOT:
            sys.exit(42)
        raise
'''
result = subprocess.run(["runuser", "-u", "daemon", "--", "python3", "-c", inode_writer, str(mount / "first")])
assert result.returncode == 42
print("Concurrent writers shared one kernel quota; the second project stayed independent.")
print("Cross-project rename/link failed and deletion released space. Sparse logical size exceeds allocation.")
PY

# A separate project exercises actual Drive accounting while ext4 enforces its
# hard limit. The test binary runs without elevated privileges.
if [[ $# == 1 ]]; then
    install -m 0755 -- "$1" "$stage/drive-test"
    fixture="$mountpoint_path/drive"
    mkdir "$fixture"
    chattr -p 42003 +P "$fixture"
    setquota -P 42003 0 8192 0 64 "$mountpoint_path"
    chown nobody "$fixture"
    runuser -u nobody -- env JADRO_QUOTA_FIXTURE="$fixture" "$stage/drive-test" \
        --ignored --exact quota::tests::project_quota_and_reservations | grep -F '1 passed'
fi
