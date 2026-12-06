import importlib.util
import sys
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from urllib.error import HTTPError

DEPLOY = Path(__file__).resolve().parents[1] / "deploy"
sys.path.insert(0, str(DEPLOY))
import provision

spec = importlib.util.spec_from_file_location("provision_backup", DEPLOY / "provision-backup.py")
backup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(backup)


class ProvisionTest(unittest.TestCase):
    def test_rejects_mismatched_readonly_and_non_linux_mounts(self):
        for reply in ("other rw ext4", "aa-bb ro ext4", "aa-bb rw ntfs", ""):
            with self.subTest(reply=reply), patch.object(provision, "output", return_value=reply):
                with self.assertRaises(RuntimeError):
                    provision.verified_mount(Path("/srv/test"), "aa-bb")

    def test_refuses_unqualified_ubuntu_release(self):
        with patch.object(provision.os, "geteuid", return_value=0, create=True), patch.object(
            Path, "read_text", return_value='ID=ubuntu\nVERSION_ID="25.10"\n'
        ):
            with self.assertRaisesRegex(RuntimeError, "24.04"):
                provision.assert_ubuntu()

    def test_readiness_polls_on_unavailable(self):
        waiting = HTTPError("https://localhost", 503, "wait", None, None)
        with patch.object(provision.time, "sleep"):
            statuses = iter([waiting, "ready"])

            def probe():
                value = next(statuses)
                if isinstance(value, HTTPError):
                    raise value
                return value

            self.assertEqual(provision.retry(probe), "ready")

    def test_does_not_overwrite_existing_backup_policy(self):
        with TemporaryDirectory() as root:
            path = Path(root) / "backup.env"
            path.write_bytes(b"existing\n")
            backup.ensure_file(path, b"existing\n")
            with self.assertRaises(RuntimeError):
                backup.ensure_file(path, b"changed\n")
            self.assertEqual(path.read_bytes(), b"existing\n")


if __name__ == "__main__":
    unittest.main()
