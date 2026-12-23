#!/usr/bin/env python3
"""Answer Core's requests to look into a backup snapshot and to copy something out of it.

Core leaves a small JSON file per request; this runs as root, because only root has the
repository's password. It only ever shows and copies what is below the listed roots, so accounts,
keys and Jadro's database stay out of reach, and it never writes over live data: a copy goes to a
folder of its own on the backup disk, where Core can read it for a week.
"""
import datetime
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import time

REQUESTS = Path(os.environ.get("JADRO_RESTORE_REQUESTS", "/var/lib/jadro-backup-requests/restore"))
ANSWERS = Path(os.environ.get("JADRO_RESTORE_ANSWERS", "/var/lib/jadro-backup-status/restore"))
GROUP = os.environ.get("JADRO_RESTORE_GROUP", "jadro-core")
IDENT = re.compile(r"[0-9a-f]{32}")
SNAPSHOT = re.compile(r"[0-9a-f]{64}")
MOST_ENTRIES = 5000
KEEP = 7 * 86400
LINGER = float(os.environ.get("JADRO_RESTORE_LINGER", "15"))


class Refused(Exception):
    """A sentence for the person who asked."""


def clean_path(text):
    if not isinstance(text, str) or len(text) > 4096 or "\0" in text or not text.startswith("/"):
        raise Refused("The path is invalid")
    path = PurePosixPath(text)
    if ".." in path.parts or str(path) != text:
        raise Refused("The path is invalid")
    return path


def roots():
    """Folders that may be browsed, from a file only root can change."""
    source = Path(os.environ["JADRO_RESTORE_ROOTS"])
    info = source.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
        raise RuntimeError("The list of restorable folders is unsafe")
    lines = (line.strip() for line in source.read_text().splitlines())
    return [clean_path(line) for line in lines if line and not line.startswith("#")]


def allowed(path, folders):
    return any(path == root or root in path.parents for root in folders)


def parse(document):
    if not isinstance(document, dict) or document.get("do") not in ("list", "copy", "forget"):
        raise Refused("The request is invalid")
    if document["do"] == "forget":
        return "forget", None, None
    snapshot = document.get("snapshot")
    if not isinstance(snapshot, str) or not SNAPSHOT.fullmatch(snapshot):
        raise Refused("The snapshot is invalid")
    path = document.get("path")
    return document["do"], snapshot, None if path == "" else clean_path(path)


def restic(*args, **options):
    return subprocess.Popen(["restic", "--retry-lock", "2m", *args], stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, **options)


def failed(command, errors):
    text = errors.decode(errors="replace").strip().splitlines()
    print("restic failed:", *text[-3:], file=sys.stderr)
    return Refused("The backup couldn't be read. Is its disk connected?")


def nodes(snapshot, *args):
    """Entries of `restic ls`, one JSON line each; the first line is the snapshot itself."""
    command = restic("ls", "--json", snapshot, *args)
    for line in command.stdout:
        entry = json.loads(line)
        if entry.get("struct_type", entry.get("message_type")) == "node" or "type" in entry:
            yield entry
    errors = command.stderr.read(65536)
    if command.wait():
        raise failed(command, errors)


def moment(entry):
    try:
        return int(datetime.datetime.fromisoformat(entry["mtime"]).timestamp())
    except (KeyError, ValueError):
        return None


def describe(entry):
    return {"path": entry["path"], "name": entry["name"], "folder": entry["type"] == "dir",
            "size_bytes": entry.get("size"), "modified_at": moment(entry)}


def listing(snapshot, path, folders):
    if path is None:
        # Only the roots this snapshot really holds.
        found = []
        for root in folders:
            entry = next((e for e in nodes(snapshot, str(root)) if e["path"] == str(root)), None)
            if entry:
                found.append(describe(entry) | {"name": str(root)})
        return {"items": found, "more": False}
    if not allowed(path, folders):
        raise Refused("That part of the backup can only be restored on the server itself")
    items = []
    for entry in nodes(snapshot, str(path)):
        # Links and devices are left out: nothing here should follow one.
        if PurePosixPath(entry["path"]).parent == path and entry["type"] in ("file", "dir"):
            items.append(describe(entry))
    items.sort(key=lambda e: (not e["folder"], e["name"].lower()))
    return {"items": items[:MOST_ENTRIES], "more": len(items) > MOST_ENTRIES}


def copy(ident, snapshot, path, folders, store, tell):
    if path is None or not allowed(path, folders):
        raise Refused("That part of the backup can only be restored on the server itself")
    files, size, kind = 0, 0, None
    for entry in nodes(snapshot, "--recursive", str(path)):
        if entry["path"] == str(path):
            kind = entry["type"]
        if entry["type"] == "file":
            files += 1
            size += entry.get("size") or 0
    if kind not in ("file", "dir"):
        raise Refused("This snapshot doesn't hold that")
    # A tar adds up to about a kilobyte for each entry.
    if shutil.disk_usage(store).free < size + files * 2048 + (1 << 30):
        raise Refused("The backup disk has too little space for a copy")
    tell({"files": files, "size_bytes": size, "folder": kind == "dir", "done_bytes": 0})
    part, target = store / f"{ident}.part", store / f"{ident}.data"
    command = restic("dump", *(["--archive", "tar"] if kind == "dir" else []), snapshot, str(path))
    digest, done, told = hashlib.sha256(), 0, time.monotonic()
    try:
        with open(os.open(part, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600), "wb") as out:
            while chunk := command.stdout.read(1 << 20):
                out.write(chunk)
                digest.update(chunk)
                done += len(chunk)
                if time.monotonic() - told > 2:
                    told = time.monotonic()
                    tell({"done_bytes": min(done, size)})
            out.flush()
            os.fsync(out.fileno())
        errors = command.stderr.read(65536)
        if command.wait():
            raise failed(command, errors)
        # The receipt: what came out is what the snapshot lists.
        got = (1, done) if kind == "file" else count(part)
        if got != (files, size):
            raise Refused("The copy doesn't match the backup, so it was thrown away")
        share(part)
        os.replace(part, target)
    finally:
        if command.poll() is None:
            command.kill()
            command.wait()
        part.unlink(missing_ok=True)
    return {"done_bytes": size, "sha256": digest.hexdigest(), "copy_bytes": done, "verified": True,
            "expires_at": int(time.time()) + KEEP}


def count(archive):
    import tarfile

    files, size = 0, 0
    with tarfile.open(archive, "r:") as tar:
        for member in tar:
            if member.isreg() or member.islnk():
                files += 1
                size += member.size
    return files, size


def share(path):
    import grp

    os.chown(path, 0, grp.getgrnam(GROUP).gr_gid)
    os.chmod(path, 0o640)


def answer(ident, record):
    path = ANSWERS / f"{ident}.json"
    part = path.with_suffix(".part")
    part.write_text(json.dumps(record, separators=(",", ":")))
    share(part)
    os.replace(part, path)


def take(path):
    """Reads and removes a request, which must be a small plain file of Core's own."""
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        raw = source.read(8193)
    path.unlink()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or len(raw) > 8192:
        raise Refused("The request is invalid")
    return json.loads(raw)


def store_folder():
    """The folder for copies, on the backup disk and on nothing that took its place."""
    mount = Path(os.environ["JADRO_BACKUP_MOUNT"])
    uuid = subprocess.run(["findmnt", "--mountpoint", str(mount), "-no", "UUID"], capture_output=True,
                          text=True, timeout=20).stdout.strip()
    if uuid != os.environ["JADRO_BACKUP_UUID"]:
        raise Refused("The backup disk isn't connected")
    import grp

    store = mount / "jadro-restored"
    store.mkdir(mode=0o750, exist_ok=True)
    if store.is_symlink():
        raise RuntimeError("The folder for copies is a link")
    os.chown(store, 0, grp.getgrnam(GROUP).gr_gid)
    os.chmod(store, 0o750)
    return store


def tidy(store):
    """Copies go after a week, and answers to lists after an hour."""
    now = time.time()
    for copy_file in store.iterdir():
        if IDENT.fullmatch(copy_file.stem) and now - copy_file.stat().st_mtime > KEEP:
            copy_file.unlink(missing_ok=True)
    for old in ANSWERS.glob("*.json"):
        try:
            kind = json.loads(old.read_text()).get("do")
        except (OSError, ValueError):
            kind = None
        if now - old.stat().st_mtime > (KEEP if kind == "copy" else 3600):
            old.unlink(missing_ok=True)


def handle(path):
    ident = path.stem
    if not IDENT.fullmatch(ident):
        path.unlink(missing_ok=True)
        return
    record = {"state": "working"}

    def tell(more):
        record.update(more)
        answer(ident, record)

    try:
        document = take(path)
        do, snapshot, target = parse(document)
        store = store_folder()
        if do == "forget":
            (store / f"{ident}.data").unlink(missing_ok=True)
            (ANSWERS / f"{ident}.json").unlink(missing_ok=True)
            return
        record.update({"do": do, "snapshot": snapshot, "path": str(target or ""), "asked_at": int(time.time())})
        if do == "list":
            tell({"state": "ready"} | listing(snapshot, target, roots()))
        else:
            tell({})
            tell({"state": "ready"} | copy(ident, snapshot, target, roots(), store, tell))
    except Refused as problem:
        tell({"state": "failed", "detail": str(problem)})
    except (OSError, ValueError, KeyError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"Restore request {ident} failed: {error!r}", file=sys.stderr)
        tell({"state": "failed", "detail": "The server couldn't do this. Its log says why"})
    finally:
        # Whatever it was, it is asked once.
        path.unlink(missing_ok=True)


def is_quick(path):
    """Anything but a copy; what isn't a plain file is refused quickly too, and never read here."""
    if not stat.S_ISREG(path.lstat().st_mode):
        return True
    with path.open("rb") as source:
        return b'"copy"' not in source.read(8192)


def main():
    os.umask(0o077)
    ANSWERS.mkdir(mode=0o750, exist_ok=True)
    # Only one of these runs at a time, so what still says "working" was cut off, by a restart say.
    for old in ANSWERS.glob("*.json"):
        try:
            record = json.loads(old.read_text())
        except (OSError, ValueError):
            continue
        if record.get("state") == "working":
            answer(old.stem, record | {"state": "failed", "detail": "It was interrupted. Try again"})
    # Looking is quick and someone waits for it, so it goes before copies.
    # The next click often follows soon, so this waits a little before it ends.
    idle = time.monotonic()
    while time.monotonic() - idle < LINGER:
        waiting = sorted(REQUESTS.glob("*.json"), key=lambda p: p.lstat().st_mtime)
        if not waiting:
            time.sleep(0.2)
            continue
        quick = [p for p in waiting if is_quick(p)]
        handle((quick or waiting)[0])
        idle = time.monotonic()
    try:
        tidy(store_folder())
    except Refused:
        pass


if __name__ == "__main__":
    main()
