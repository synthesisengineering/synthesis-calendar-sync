"""Exercise the real file exchange with temporary files and an isolated authority."""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import google_direction as g
import update_planner as u


class PlannerInstall(unittest.TestCase):
    def setUp(self):
        self.addCleanup(os.umask, os.umask(0o077))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch.object(u.paired, "ROOT", self.root))
        self.enterContext(patch.object(u.installer, "verify_install"))
        self.enterContext(patch.object(u, "BEFORE", u.paired.sha(b"previous")))
        # Pin both ends of the historical upgrade in its own fixture. The current
        # planner belongs to the combined desktop + worker installer.
        self.source = self.root / "source"
        self.source.mkdir()
        (self.source / u.MODULE).write_bytes(b"fixture planner")
        self.enterContext(
            patch.object(u, "__file__", str(self.source / "update_planner.py"))
        )
        self.enterContext(patch.object(u, "AFTER", u.paired.sha(b"fixture planner")))
        self.enterContext(patch.object(u.ui, "run", return_value=b"travel"))
        self.job = self.enterContext(
            patch.object(
                u.subprocess,
                "check_output",
                return_value="\tstate = not running\n\trun interval = 300 seconds\n",
            )
        )
        self.session = self.enterContext(patch.object(u.paired.Bridge, "call"))
        self.enterContext(patch.object(u.time, "time", return_value=140))
        self.session.return_value = {
            "jobs": {
                "home": "home",
                "origin": "travel",
                "active": True,
                "pending": None,
                "running": True,
            },
            "now": 139,
        }
        self.hashes = {"modules": {u.MODULE: u.BEFORE, "other": "fixed"}}
        self.config = dict(
            self.hashes,
            device="travel",
            home="home",
            destination="bound",
            selected=["fixture"],
        )
        g.atomic(self.root / "hashes.json", self.hashes)
        g.atomic(self.root / "local.json", self.config)
        g.atomic(
            self.root / "status.json", {"at": 120, "mode": "sync", "settling": True}
        )
        (self.root / u.MODULE).write_bytes(b"previous")
        self.saved = {f: (self.root / f).read_bytes() for f in u.FILES}

    def unchanged(self):
        self.assertEqual(self.saved, {f: (self.root / f).read_bytes() for f in u.FILES})

    def test_only_the_planner_changes_under_a_stale_run_record(self):
        u.install("travel", u.AFTER)
        self.session.assert_called_once_with("inspect")
        (backup,) = self.root.glob("before-planner-*")
        self.assertEqual(self.saved, {f: (backup / f).read_bytes() for f in u.FILES})
        self.assertEqual(u.ui.digest(self.root / u.MODULE), u.AFTER)
        self.config["modules"][u.MODULE] = u.AFTER
        self.assertEqual(u.mesh.load(self.root / "local.json"), self.config)
        self.assertEqual(u.mesh.load(self.root / "hashes.json"), self.hashes)
        u.install("travel", u.AFTER)
        self.assertEqual(len(list(self.root.glob("before-planner-*"))), 1)

    def test_changed_source_does_not_enter_the_worker(self):
        (self.source / u.MODULE).write_bytes(b"unreviewed planner")
        with self.assertRaisesRegex(g.Halt, "unexpected planner source"):
            u.install("travel", u.AFTER)
        self.unchanged()
        self.session.assert_not_called()

    def test_no_overlap_pending_operation_or_wrong_machine(self):
        with self.assertRaises(g.Halt):
            u.install("home", u.AFTER)
        with u.paired.locked([self.root]), self.assertRaises(BlockingIOError):
            u.install("travel", u.AFTER)
        self.session.return_value["jobs"]["pending"] = {"event": "stub"}
        with self.assertRaises(g.Halt):
            u.install("travel", u.AFTER)
        self.session.return_value["jobs"]["pending"] = None
        self.job.return_value = "\tstate = running\n\trun interval = 300 seconds\n"
        with self.assertRaises(g.Halt):
            u.install("travel", u.AFTER)
        self.unchanged()

    def test_interrupted_manifest_swap_recovers_exact_files(self):
        real = u.ui.swap
        count = 0

        def swap(a, b):
            nonlocal count
            count += 1
            if count == 3:
                raise OSError("test interruption")
            real(a, b)

        with patch.object(u.ui, "swap", swap), self.assertRaises(OSError):
            u.install("travel", u.AFTER)
        self.unchanged()
