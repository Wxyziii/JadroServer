import importlib.util
from pathlib import Path
import unittest

path = Path(__file__).resolve().parents[1] / "deploy" / "backup-schedule.py"
spec = importlib.util.spec_from_file_location("backup_schedule", path)
controller = importlib.util.module_from_spec(spec)
spec.loader.exec_module(controller)


class BackupScheduleTests(unittest.TestCase):
    def test_calendar_is_normalized_and_uses_utc(self):
        policy = controller.checked_policy({"policy": {"hour_utc": 2, "minute_utc": 30, "weekdays": [5, 1, 3]}})
        self.assertEqual(policy["weekdays"], [1, 3, 5])
        self.assertEqual(controller.timer_override(policy), controller.STAMP + b"[Timer]\nOnCalendar=\nOnCalendar=Mon,Wed,Fri *-*-* 02:30:00 UTC\n")

    def test_null_restores_host_configuration(self):
        self.assertIsNone(controller.timer_override(controller.checked_policy({"policy": None})))

    def test_rejects_unexpected_fields_and_values(self):
        policy = {"hour_utc": 1, "minute_utc": 30, "weekdays": [1]}
        for extra in [{"hour_utc": True}, {"minute_utc": 60}, {"weekdays": [1, 1]}, {"weekdays": []},
                      {"weekdays": [7]}, {"weekdays": ["Mon"]}, {"unit": "other.service"}]:
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                controller.checked_policy({"policy": policy | extra})
        with self.assertRaises(ValueError):
            controller.checked_policy({})
