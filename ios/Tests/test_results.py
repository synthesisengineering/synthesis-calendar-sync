"""Exercise the mobile release checks without launching a simulator."""

import re
import unittest
from pathlib import Path

from verify_results import DENIED, EDITING, UI, reports, verify


def fixture(suite="CalendarSyncUITests", methods=UI):
    cases = [
        {
            "nodeIdentifier": f"{suite}/{method}()",
            "nodeType": "Test Case",
            "name": method,
            "result": "Passed",
        }
        for method in methods
    ]
    root = {"name": "CalendarSync", "nodeType": "Test Plan", "result": "Passed", "children": cases}
    return {
        "devices": [{"deviceId": "CI", "platform": "iOS Simulator"}],
        "testNodes": [root],
    }


class ResultsTests(unittest.TestCase):
    def test_expected_names_match_the_swift_suites(self):
        root = Path(__file__).resolve().parent
        for folder, expected in (("UI", UI), ("Device", (DENIED, EDITING))):
            names = [
                name
                for source in (root / folder).glob("*.swift")
                for name in re.findall(r"(?m)^\s*func\s+(test\w+)\s*\(", source.read_text())
            ]
            self.assertCountEqual(names, expected)

    def test_all_layouts_and_both_eventkit_reports(self):
        for family in ("iPhone", "DUO", "PAD"):
            items = list(reports(family))
            self.assertEqual(items[0], (family, "CalendarSyncUITests", UI))
            self.assertEqual(len(items), 3 if family == "iPhone" else 1)
            for _, suite, methods in items:
                verify(fixture(suite, methods), "CI", suite, methods)

    def test_missing_repeated_or_unrelated_cases_are_rejected(self):
        for methods in (UI[:-1], UI[:-1] + UI[:1], UI + ("testUnrelated",), ()):
            with self.subTest(methods=methods), self.assertRaises(ValueError):
                verify(fixture(methods=methods), "CI", "CalendarSyncUITests", UI)

    def test_wrong_device_or_permission_cannot_substitute(self):
        with self.assertRaises(ValueError):
            verify(fixture(), "another", "CalendarSyncUITests", UI)
        _, suite, denied = list(reports("iPhone"))[1]
        with self.assertRaises(ValueError):
            verify(fixture(suite, (EDITING,)), "CI", suite, denied)

    def test_failed_bundle_and_skipped_cases_are_rejected(self):
        for level, result in (("root", "Failed"), ("case", "Skipped"), ("case", "Failed")):
            report = fixture()
            root = report["testNodes"][0]
            node = root if level == "root" else root["children"][0]
            node["result"] = result
            with self.subTest(result=result), self.assertRaises(ValueError):
                verify(report, "CI", "CalendarSyncUITests", UI)
