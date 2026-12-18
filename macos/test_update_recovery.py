"""Rehearse both roles using temporary profiles, an invented lease and real exchanges."""

import os
import plistlib
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import google_direction as g
import update_recovery as u


class RecoveryUpdate(unittest.TestCase):
    def setUp(self):
        self.addCleanup(os.umask, os.umask(0o077))
        base = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.root = base / "live"
        self.health = base / "health"
        self.bins = base / "build"
        for folder in (self.root, self.health, self.bins):
            folder.mkdir(mode=0o700)
        self.enterContext(patch.object(u.paired, "ROOT", self.root))
        self.enterContext(patch.object(u.ui, "HEALTH", self.health))
        self.enterContext(patch.object(u.ui, "JOB", base / "health.plist"))
        self.enterContext(patch.object(u.installer, "JOB", base / "timer.plist"))
        self.enterContext(
            patch.object(u.installer, "arguments", return_value=["worker"])
        )
        self.enterContext(patch.object(u.installer, "verify_install"))
        self.enterContext(patch.object(u.ui, "verify"))
        self.enterContext(patch.object(u.time, "time", return_value=140))
        self.enterContext(patch.object(u, "BEFORE", u.paired.sha(b"old worker")))
        # Rehearse the historical installer with the fixture's current source.
        # Its deployment hash stays pinned to the actual recovery release.
        self.enterContext(
            patch.object(u, "AFTER", u.ui.digest(u.installer.SOURCE / u.MODULE))
        )
        self.machine = "travel"
        self.running = False

        def command(name, *args):
            if name == "/usr/sbin/scutil":
                return self.machine.encode()
            self.assertEqual((name, args[0]), ("/bin/launchctl", "print"))
            seconds = 300 if args[1].endswith("Paired") else 60
            state = "running" if self.running else "not running"
            return f"\tstate = {state}\n\trun interval = {seconds} seconds\n\tlast exit code = 0\n".encode()

        self.enterContext(patch.object(u.ui, "run", side_effect=command))
        self.health_job = u.ui.job_spec()
        self.sync_job = dict(
            self.health_job,
            Label=u.installer.LABEL,
            ProgramArguments=["worker"],
            StartInterval=300,
        )
        u.ui.JOB.write_bytes(plistlib.dumps(self.health_job))
        u.installer.JOB.write_bytes(plistlib.dumps(self.sync_job))
        self.inspect = self.enterContext(patch.object(u.paired.Bridge, "call"))
        self.state = {
            "home": "home",
            "holder": "home",
            "origin": "travel",
            "generation": 6,
            "active": True,
            "running": False,
            "expires": 990,
            "last_pass": 115,
            "pending": None,
        }
        self.inspect.return_value = {"now": 139, "jobs": self.state}
        self.status = {
            "at": 120,
            "mode": "sync",
            "role": "standby",
            "observing": False,
            "primary": True,
            "generation": 6,
            "pending": 0,
            "expires": 990,
        }
        self.hashes = {
            "modules": {u.MODULE: u.BEFORE, "untouched": "unchanged"},
            "bridgeHash": "same",
        }
        self.local = dict(
            self.hashes,
            device="travel",
            home="home",
            access="workspace",
            accounts=["first", "second"],
            destination="default",
        )
        (self.bins / u.ui.REPORTER).write_bytes(b"new reporter")
        self.reporter = self.health / u.ui.REPORTER
        self.reporter.write_bytes(b"old reporter")
        (self.root / u.MODULE).write_bytes(b"old worker")
        self.record()
        self.digest = u.build(self.bins)

    def record(self):
        g.atomic(self.root / "status.json", self.status)
        g.atomic(self.root / "local.json", self.local)
        g.atomic(self.root / "hashes.json", self.hashes)
        self.before = {
            p: p.read_bytes()
            for p in [
                self.reporter,
                u.installer.JOB,
                u.ui.JOB,
                *self.root.glob("*.json"),
                self.root / u.MODULE,
            ]
        }

    def install(self):
        u.install(self.machine, self.bins, self.digest)

    def unchanged(self):
        for path, data in self.before.items():
            self.assertEqual(data, path.read_bytes())

    def check_update(self):
        self.install()
        self.inspect.assert_called_once_with("inspect")
        self.assertEqual(self.reporter.read_bytes(), b"new reporter")
        self.assertEqual(self.reporter.stat().st_mode & 0o777, 0o700)
        self.assertEqual(u.ui.digest(self.root / u.MODULE), u.AFTER)
        self.local["modules"][u.MODULE] = u.AFTER
        self.assertEqual(u.mesh.load(self.root / "local.json"), self.local)
        self.assertEqual(u.mesh.load(self.root / "hashes.json"), self.hashes)
        (backup,) = self.root.glob("before-recovery-*")
        for path, data in self.before.items():
            if path in (u.installer.JOB, u.ui.JOB, self.root / "status.json"):
                self.assertEqual(path.read_bytes(), data)
            else:
                self.assertEqual((backup / path.name).read_bytes(), data)
        self.install()
        self.assertEqual(self.inspect.call_count, 1)
        self.assertEqual(len(list(self.root.glob("before-recovery-*"))), 1)

    def test_travel(self):
        self.check_update()

    def test_home(self):
        self.machine = "home"
        self.local.update(device="home", access="native", automaticHandback=True)
        self.status.update(
            role="writer",
            writes=0,
            google=[
                {
                    "missing": 0,
                    "new_duplicate_count": 0,
                    "owned_overlap_seconds": 0,
                    "return_copies": 0,
                }
            ],
        )
        self.record()
        self.check_update()

    def test_deny_change_while_active_or_stale(self):
        for field, bad in (
            ("running", True),
            ("pending", {"op": "sample"}),
            ("generation", 7),
            ("holder", "travel"),
            ("expires", 144),
            ("active", False),
            ("last_pass", -300),
            ("safety", {"paused": True}),
        ):
            with (
                self.subTest(field=field),
                patch.dict(self.state, {field: bad}),
                self.assertRaises(g.Halt),
            ):
                self.install()
        with u.paired.locked([self.root]), self.assertRaises(BlockingIOError):
            self.install()
        self.running = True
        with self.assertRaises(g.Halt):
            self.install()
        self.unchanged()

    def test_reject_changed_artifact_or_bad_health(self):
        for key, value in (
            ("error", "failed"),
            ("gap_minutes", 5),
            ("settling", True),
            ("pending", 1),
            ("role", "writer"),
        ):
            with patch.dict(self.status, {key: value}), self.assertRaises(g.Halt):
                self.record()
                self.install()
            self.unchanged()
        self.record()
        (self.bins / u.ui.REPORTER).write_bytes(b"unexpected change")
        with self.assertRaises(g.Halt):
            self.install()
        self.unchanged()

    def test_interruption_restores_worker_manifests_and_reporter(self):
        real = u.ui.swap
        for at in range(1, 5):
            calls = 0

            def stop(a, b, at=at):
                nonlocal calls
                calls += 1
                if calls == at:
                    raise OSError("interrupted")
                real(a, b)

            with (
                self.subTest(step=at),
                patch.object(u.ui, "swap", side_effect=stop),
                self.assertRaises(OSError),
            ):
                self.install()
            self.unchanged()
        with (
            patch.object(
                u.installer,
                "verify_install",
                side_effect=[None, None, OSError("verification"), None],
            ),
            self.assertRaises(OSError),
        ):
            self.install()
        self.unchanged()
