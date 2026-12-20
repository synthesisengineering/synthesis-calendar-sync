"""Exercise the installer and rollback using temporary files and an invented pair."""

import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import google_direction as g
import update_icloud_order as u


class Repair(unittest.TestCase):
    def setUp(self):
        self.addCleanup(os.umask, os.umask(0o077))
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch.object(u.paired, "ROOT", self.root))
        self.enterContext(patch.object(u.ui, "HEALTH", self.root))
        self.enterContext(patch.object(u.ui, "verify"))
        self.enterContext(patch.object(u.ui, "run", return_value=b"home"))
        self.enterContext(patch.object(u.installer, "verify_install"))
        self.enterContext(patch.object(u, "BEFORE", u.paired.sha(b"old")))
        self.enterContext(patch.object(u.time, "time", return_value=135))
        self.enterContext(patch.object(u, "idle"))
        self.inspect = self.enterContext(patch.object(u.paired.Bridge, "call"))
        self.graph = {
            "directions": [[i, j] for i in range(3) for j in range(3) if i != j]
            + [[0, 3]],
            "protected": [0, 1, 2],
        }
        self.enterContext(
            patch.object(u.paired.settings, "report", return_value=self.graph)
        )
        self.enterContext(
            patch.object(
                u.paired,
                "bind",
                return_value=({"protected": list(range(7)), "routing": {}}, [], None),
            )
        )
        (self.root / "bin").mkdir()
        (self.root / "bin/calendar-inspect").write_bytes(b"inspector")
        (self.root / u.MODULE).write_bytes(b"old")
        before = {
            **u.package.BASELINE,
            u.MODULE: u.BEFORE,
            "paired_guard.py": u.package.REVIEW_HASH,
        }
        hashes = {"inspectionHash": u.paired.sha(b"inspector"), "modules": before}
        self.local = dict(
            hashes,
            home="home",
            device="home",
            access="native",
            group="g",
            accounts=["a", "b", "c"],
            automaticHandback=True,
            destination="destination",
        )
        self.jobs = {
            "active": True,
            "running": False,
            "pending": None,
            "holder": "home",
            "home": "home",
            "origin": "travel",
            "journal": {},
            "generation": 5,
        }
        self.snap = {"now": 134, "jobs": self.jobs}
        self.inspect.return_value = self.snap
        self.peer = {
            "group": "g",
            "home": False,
            "check": {"at": 133, "signal": "failed"},
        }
        self.status = {"mode": "sync", "at": 130, "error": u.CONFLICT}
        for name, data in (
            ("local.json", self.local),
            ("hashes.json", hashes),
            ("status.json", self.status),
            ("peer.json", self.peer),
        ):
            g.atomic(self.root / name, data)
        self.old = {f: (self.root / f).read_bytes() for f in u.FILES}

    def test_real_exchange_after_isolated_rehearsal(self):
        pin = u.run("home")
        self.inspect.assert_not_called()
        self.assertEqual(self.old, {f: (self.root / f).read_bytes() for f in u.FILES})
        u.run("home", pin)
        self.inspect.assert_called_once_with("inspect")
        (backup,) = self.root.glob("before-move-order-*")
        for name in u.FILES:
            self.assertEqual(self.old[name], (backup / "previous" / name).read_bytes())
        self.local["modules"][u.MODULE] = u.AFTER
        self.assertEqual(u.mesh.load(self.root / "local.json"), self.local)
        self.assertEqual(u.ui.digest(self.root / u.MODULE), u.AFTER)
        u.run("home", pin)
        self.inspect.assert_called_once_with("inspect")

    def test_changed_record_or_wrong_host_stops_before_install(self):
        pin = u.run("home")
        with self.assertRaises(g.Halt):
            u.run("travel", pin)
        g.atomic(self.root / "local.json", dict(self.local, destination="different"))
        with self.assertRaisesRegex(g.Halt, "different rehearsal"):
            u.run("home", pin)
        self.inspect.assert_not_called()

    def test_interruption_rolls_back_even_after_exchange(self):
        pin = u.run("home")
        original = u.ui.swap

        def after_rename(a, b):
            original(a, b)
            if a.name == "hashes.json":
                raise OSError("lost reply")

        with patch.object(u.ui, "swap", after_rename), self.assertRaises(OSError):
            u.run("home", pin)
        self.assertEqual(self.old, {f: (self.root / f).read_bytes() for f in u.FILES})

    def test_unsettled_or_wrong_authority_never_installs(self):
        pin = u.run("home")
        for field, value in (
            ("active", False),
            ("running", True),
            ("pending", {"work": 1}),
            ("holder", "travel"),
            ("safety", {"bulk": {"operations": 1}}),
            ("safety", {"paused": True}),
            ("proposal", {"future": 1}),
        ):
            with (
                self.subTest(field=field),
                patch.dict(self.jobs, {field: value}),
                self.assertRaises(g.Halt),
            ):
                u.run("home", pin)
            self.assertEqual(
                self.old, {f: (self.root / f).read_bytes() for f in u.FILES}
            )

    def test_travel_requires_healthy_followup(self):
        local = dict(self.local, device="travel")
        with (
            patch.object(
                u.package, "window", side_effect=g.Halt("no primary")
            ) as check,
            self.assertRaises(g.Halt),
        ):
            u.settled(
                "travel", local, self.status, dict(self.peer, home=True), self.snap, 135
            )
        check.assert_called_once_with("travel", local)

    def test_wrong_age_group_routes_or_sender_fails(self):
        for peer in [
            dict(self.peer, group="x"),
            dict(self.peer, home=True),
            dict(self.peer, check=dict(self.peer["check"], at=-600)),
        ]:
            with self.assertRaises(g.Halt):
                u.settled("home", self.local, self.status, peer, self.snap, 135)
        self.graph["directions"].pop()
        with self.assertRaises(g.Halt):
            u.settled("home", self.local, self.status, self.peer, self.snap, 135)
