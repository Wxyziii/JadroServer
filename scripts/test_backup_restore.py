#!/usr/bin/env python3
"""The restore helper against a real Restic repository. Needs Linux, root and restic."""
import grp
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest

HELPER = Path(__file__).resolve().parent.parent / "deploy/backup-restore.py"


@unittest.skipUnless(sys.platform == "linux" and os.geteuid() == 0 and shutil.which("restic"), "needs Linux, root and restic")
class Restore(unittest.TestCase):
    def setUp(self):
        self.base = Path(tempfile.mkdtemp(prefix="jadro-restore-"))
        self.addCleanup(shutil.rmtree, self.base)
        b = self.base
        for name in ("data/drive/users/a b", "data/secret", "requests", "answers", "mount", "bin"):
            (b / name).mkdir(parents=True)
        (b / "data/drive/users/a b/note.txt").write_text("hello\n")
        (b / "data/drive/users/a b/Łódź.bin").write_bytes(os.urandom(3_000_000))
        os.symlink("/etc/shadow", b / "data/drive/users/a b/link")
        (b / "data/secret/key").write_text("secret\n")
        (b / "password").write_text("x\n")
        (b / "roots").write_text(f"# folders\n{b}/data/drive\n{b}/data/missing\n")
        # Stands in for the mounted disk.
        (b / "bin/findmnt").write_text("#!/bin/sh\necho ${FAKE_UUID:-ABCD}\n")
        (b / "bin/findmnt").chmod(0o755)
        self.env = os.environ | {
            "PATH": f"{b}/bin:{os.environ['PATH']}", "RESTIC_REPOSITORY": f"{b}/mount/restic",
            "RESTIC_PASSWORD_FILE": f"{b}/password", "RESTIC_CACHE_DIR": f"{b}/cache", "JADRO_BACKUP_MOUNT": f"{b}/mount",
            "JADRO_BACKUP_UUID": "ABCD", "JADRO_RESTORE_ROOTS": f"{b}/roots", "JADRO_RESTORE_REQUESTS": f"{b}/requests",
            "JADRO_RESTORE_ANSWERS": f"{b}/answers", "JADRO_RESTORE_GROUP": grp.getgrgid(0).gr_name, "JADRO_RESTORE_LINGER": "0.1"}
        subprocess.run(["restic", "init", "-q"], env=self.env, check=True)
        out = subprocess.run(["restic", "backup", "--json", f"{b}/data"], env=self.env, check=True, capture_output=True, text=True).stdout
        self.snapshot = json.loads(out.splitlines()[-1])["snapshot_id"]

    def ask(self, ident="a" * 32, **env):
        def go(**request):
            (self.base / "requests" / f"{ident}.json").write_text(json.dumps(request))
            subprocess.run([sys.executable, "-I", str(HELPER)], env=self.env | env, check=True, capture_output=True, timeout=60)
            self.assertEqual(list((self.base / "requests").iterdir()), [])
            path = self.base / "answers" / f"{ident}.json"
            return json.loads(path.read_text()) if path.exists() else None
        return go

    def test_looks_around(self):
        top = self.ask()(do="list", snapshot=self.snapshot, path="")
        self.assertEqual([e["path"] for e in top["items"]], [f"{self.base}/data/drive"])
        inside = self.ask()(do="list", snapshot=self.snapshot, path=f"{self.base}/data/drive/users/a b")
        self.assertEqual([(e["name"], e["folder"]) for e in inside["items"]], [("note.txt", False), ("Łódź.bin", False)])
        self.assertEqual(inside["items"][1]["size_bytes"], 3_000_000)

    def test_keeps_the_rest_to_itself(self):
        for path in (f"{self.base}/data/secret", f"{self.base}/data/secret/key", "/etc", "/", f"{self.base}/data/drive/../secret",
                     f"{self.base}/data/drivers", f"{self.base}/data/drive/", "relative"):
            for do in ("list", "copy"):
                got = self.ask()(do=do, snapshot=self.snapshot, path=path)
                self.assertEqual(got["state"], "failed", path)
                self.assertNotIn("items", got)
        self.assertEqual(self.ask()(do="copy", snapshot=self.snapshot, path="")["state"], "failed")
        self.assertEqual(self.ask()(do="list", snapshot="--help", path="")["state"], "failed")
        self.assertEqual(list((self.base / "mount/jadro-restored").glob("*")), [])

    def test_copies_a_file_and_a_folder(self):
        source = self.base / "data/drive/users/a b"
        got = self.ask()(do="copy", snapshot=self.snapshot, path=f"{source}/Łódź.bin")
        self.assertEqual((got["state"], got["verified"], got["files"]), ("ready", True, 1), got)
        copy = self.base / "mount/jadro-restored" / ("a" * 32 + ".data")
        self.assertEqual(copy.read_bytes(), (source / "Łódź.bin").read_bytes())
        self.assertEqual(copy.stat().st_mode & 0o777, 0o640)
        got = self.ask("b" * 32)(do="copy", snapshot=self.snapshot, path=f"{self.base}/data/drive")
        self.assertEqual((got["state"], got["files"], got["folder"]), ("ready", 2, True), got)
        with tarfile.open(copy.with_name("b" * 32 + ".data")) as tar:
            names = {Path(m.name).name for m in tar if m.isreg()}
        self.assertEqual(names, {"note.txt", "Łódź.bin"})
        self.assertIsNone(self.ask()(do="forget"))
        self.assertFalse(copy.exists())

    def test_needs_the_right_disk(self):
        got = self.ask(FAKE_UUID="OTHER")(do="list", snapshot=self.snapshot, path="")
        self.assertIn("isn't connected", got["detail"])

    def test_odd_requests_go_away(self):
        requests = self.base / "requests"
        os.symlink("/dev/zero", requests / ("c" * 32 + ".json"))
        (requests / "x.json").write_text("{}")
        (requests / ("d" * 32 + ".json")).write_text("not json")
        subprocess.run([sys.executable, "-I", str(HELPER)], env=self.env, check=True, capture_output=True, timeout=30)
        self.assertEqual(list(requests.iterdir()), [])
        self.assertTrue(Path("/dev/zero").exists())

    def test_an_interrupted_copy_says_so(self):
        cut = self.base / "answers" / ("e" * 32 + ".json")
        cut.write_text(json.dumps({"do": "copy", "state": "working", "path": "/x"}))
        self.ask()(do="list", snapshot=self.snapshot, path="")
        self.assertEqual(json.loads(cut.read_text())["state"], "failed")

    def test_old_copies_go(self):
        self.ask()(do="copy", snapshot=self.snapshot, path=f"{self.base}/data/drive/users/a b/note.txt")
        copy = self.base / "mount/jadro-restored" / ("a" * 32 + ".data")
        week = time.time() - 8 * 86400
        os.utime(copy, (week, week))
        self.ask("b" * 32)(do="list", snapshot=self.snapshot, path="")
        self.assertFalse(copy.exists())


if __name__ == "__main__":
    unittest.main()
