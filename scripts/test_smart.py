import runpy
from pathlib import Path
import unittest


extract = runpy.run_path(str(Path(__file__).resolve().parents[1] / "deploy" / "smart-collect.py"))["extract"]


class SmartCollectorTest(unittest.TestCase):
    def test_omits_unavailable_health(self):
        self.assertIsNone(extract("fixture-disk", {}))

    def test_preserves_failed_health_and_excludes_device_identity(self):
        result = extract("fixture-disk", {
            "serial_number": "synthetic",
            "smart_status": {"passed": False},
            "temperature": {"current": 33},
            "power_on_time": {"hours": 42},
            "nvme_smart_health_information_log": {"media_errors": 1},
        })
        self.assertEqual(result, {
            "label": "fixture-disk", "passed": False, "temperature_celsius": 33,
            "power_on_hours": 42, "media_errors": 1,
        })
