"""Exercise the backup runner's Restic contract without host configuration."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import sys
import tempfile
import unittest

PUBLISHER = Path(__file__).resolve().parents[1] / "deploy/backup-inventory.py"


def summary(data):
    return subprocess.run([sys.executable, PUBLISHER, "backup-id"], input=data,
                          capture_output=True, check=True).stdout.decode().strip()


class SummaryTests(unittest.TestCase):
    def test_require_one_valid_summary(self):
        valid = b'{"message_type":"summary","snapshot_id":"abcd1234"}\n'
        self.assertEqual(summary(valid), "abcd1234")
        for bad in (b"", valid * 2, valid.replace(b"abcd1234", b"latest"), b"{}"):
            with self.assertRaises(subprocess.CalledProcessError):
                summary(bad)


@unittest.skipUnless(os.name == "posix" and shutil.which("restic"), "requires local Restic")
class ResticTests(unittest.TestCase):
    def test_isolated_round_trip(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            env = {"PATH": os.environ["PATH"], "HOME": str(root), "TMPDIR": str(root),
                   "RESTIC_PASSWORD": secrets.token_hex(32), "RESTIC_REPOSITORY": str(root / "repo")}

            def run(*args):
                return subprocess.run(["restic", *args], cwd=root, env=env, check=True,
                                      timeout=90, capture_output=True).stdout

            run("init")
            folder = root / "data" / "folder"
            folder.mkdir(parents=True)
            db = root / "core.db"
            db.write_bytes(os.urandom(4096))
            item = folder / "test file"
            item.write_bytes(os.urandom(8192))
            item.chmod(0o640)
            (folder / "skip").write_text("excluded")
            (root / "paths").write_text(str(folder) + "\n")
            (root / "exclude").write_text("skip\n")
            sid = summary(run("backup", "--json", "--tag", "jadro", "--files-from-verbatim",
                              "paths", "--exclude-file", "exclude", str(db)))
            run("check", "--read-data")
            self.assertEqual(run("dump", sid, str(db)), db.read_bytes())
            nodes = [json.loads(line) for line in run("ls", "--json", sid).splitlines()]
            self.assertIn(str(item), [node.get("path") for node in nodes])
            self.assertNotIn(str(folder / "skip"), [node.get("path") for node in nodes])
            for name, selection in (("file", item), ("directory", folder), ("full", None)):
                target = root / name
                args = ["--include", str(selection)] if selection else []
                run("restore", sid, "--verify", "--target", str(target), *args)
                restored = target / item.relative_to("/")
                self.assertEqual(hashlib.sha256(restored.read_bytes()).digest(),
                                 hashlib.sha256(item.read_bytes()).digest())
                self.assertEqual(restored.stat().st_mode & 0o777, 0o640)
                self.assertEqual((target / db.relative_to("/")).exists(), selection is None)
            run("forget", "--dry-run", "--tag", "jadro", "--keep-daily", "1")
            self.assertEqual(len(json.loads(run("snapshots", "--json"))), 1)
