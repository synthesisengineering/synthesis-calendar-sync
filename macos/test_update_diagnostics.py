"""Exercise the complete exchange with disposable files on each role."""

import unittest
from unittest.mock import patch

import google_direction as g
import test_update_recovery as fixtures
import update_diagnostics as u


class DiagnosticUpdate(unittest.TestCase):
    def setUp(self):
        f = self.f = fixtures.RecoveryUpdate()
        f.setUp()
        self.addCleanup(f.doCleanups)
        home = f.root.parent
        self.enterContext(patch.object(u.Path, "home", return_value=home))
        self.app = home / "Applications/Synthesis Calendar Sync Preview 2.app"
        self.legacy = home / "Applications/Synthesis Calendar Sync.app"
        (self.legacy / u.COMMAND).parent.mkdir(parents=True)
        (self.legacy / u.COMMAND).write_bytes(b"older inactive command")
        self.enterContext(patch.object(u.ui, "APP", self.legacy))
        self.link = home / ".local/bin" / u.ui.CLI
        self.link.parent.mkdir(parents=True)
        self.link.symlink_to(self.app / u.COMMAND)
        self.enterContext(patch.object(u, "confirm"))
        self.enterContext(
            patch.object(
                u,
                "app_pin",
                side_effect=lambda path: {
                    str(u.COMMAND): u.ui.digest(path / u.COMMAND)
                },
            )
        )

        def stage(app, target, binaries):
            (target / u.COMMAND).parent.mkdir(parents=True)
            (target / u.COMMAND).write_bytes((binaries / u.ui.CLI).read_bytes())
            return u.app_pin(app), u.app_pin(target)

        self.stage = self.enterContext(patch.object(u, "stage", side_effect=stage))
        (self.app / u.COMMAND).parent.mkdir(parents=True)
        (self.app / u.COMMAND).write_bytes(b"old command")
        (f.bins / u.ui.CLI).write_bytes(b"new command")
        (f.root / "bin").mkdir(mode=0o700)
        self.target = f.root / "bin/calendar-inspect"
        f.local["group"] = "example"
        f.local["modules"][u.MODULE] = u.recovery.AFTER
        (f.root / u.MODULE).write_bytes((u.installer.SOURCE / u.MODULE).read_bytes())
        self.digest = u.build(f.bins)
        self.peer = {
            "home": True,
            "group": "example",
            "check": {
                "primary": True,
                "signal": "checked",
                "generation": 6,
                "expires": 980,
                "at": 115,
                "coverage": {
                    "gap_minutes": 0,
                    "review": 0,
                    "unresolved": 0,
                    "delayed": 0,
                },
            },
        }
        self.save()

    def save(self):
        self.f.record()
        g.atomic(self.f.health / "peer.json", self.peer)

    def install(self):
        u.install(self.f.machine, self.f.bins, self.digest)
        self.f.inspect.assert_not_called()

    def installed(self):
        f = self.f
        self.install()
        local = u.mesh.load(f.root / "local.json")
        self.assertEqual(local["inspectionHash"], u.ui.digest(self.target))
        self.assertEqual(local["bridgeHash"], f.local["bridgeHash"])
        self.assertEqual(self.target.read_bytes(), b"new command")
        self.assertEqual((self.app / u.COMMAND).read_bytes(), b"new command")
        (backup,) = f.root.glob("before-diagnostics-*")
        self.assertEqual(
            (backup / self.app.name / u.COMMAND).read_bytes(), b"old command"
        )
        for k in u.FILES:
            self.assertEqual(
                (backup / ("incoming-" + k)).read_bytes(), f.before[f.root / k]
            )
        for path, data in f.before.items():
            if path.name not in u.FILES:
                self.assertEqual(path.read_bytes(), data)
        self.install()
        self.assertEqual(len(list(f.root.glob("before-diagnostics-*"))), 1)

    def test_travel(self):
        self.installed()

    def test_rehearse_and_install_use_only_the_active_link(self):
        u.rehearse(self.f.bins)
        self.assertEqual(self.stage.call_args.args[0], self.app)
        self.assertEqual((self.app / u.COMMAND).read_bytes(), b"old command")
        self.installed()
        self.assertEqual(self.link.read_bytes(), b"new command")
        self.assertEqual(
            (self.legacy / u.COMMAND).read_bytes(), b"older inactive command"
        )

    def test_unrecognized_command_is_refused(self):
        misplaced = self.legacy / u.ui.CLI
        misplaced.write_bytes(b"different path")
        self.link.unlink()
        self.link.symlink_to(misplaced)
        with self.assertRaises(g.Halt):
            u.rehearse(self.f.bins)
        with self.assertRaises(g.Halt):
            self.install()
        self.stage.assert_not_called()
        self.f.unchanged()

    def test_link_retargeted_after_staging(self):
        old_stage = self.stage.side_effect

        def retarget(app, target, bins):
            pins = old_stage(app, target, bins)
            self.link.unlink()
            self.link.symlink_to(self.legacy / u.COMMAND)
            return pins

        self.stage.side_effect = retarget
        with self.assertRaises(g.Halt):
            self.install()
        self.f.unchanged()
        self.assertFalse(self.target.exists())
        self.assertEqual(self.link.read_bytes(), b"older inactive command")
        self.assertEqual((self.app / u.COMMAND).read_bytes(), b"old command")

    def test_home(self):
        f = self.f
        f.machine = "home"
        f.status.update(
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
        f.local.update(device="home", automaticHandback=True)
        self.peer["home"] = False
        self.peer["check"].update(signal="standby", coverage=None)
        self.save()
        self.installed()

    def test_refuse_pending_stale_conflicting_or_running(self):
        f = self.f
        for field, value in (("pending", 1), ("generation", 9), ("at", -800)):
            with patch.dict(f.status, {field: value}):
                self.save()
                with self.assertRaises(g.Halt):
                    self.install()
                f.unchanged()
        f.running = True
        self.save()
        with self.assertRaises(g.Halt):
            self.install()
        f.unchanged()
        self.assertFalse(self.target.exists())

    def test_rollback_after_exchange(self):
        f = self.f
        with (
            patch.object(
                u.installer,
                "verify_install",
                side_effect=[None, None, g.Halt("injected")],
            ),
            self.assertRaises(g.Halt),
        ):
            self.install()
        f.unchanged()
        self.assertFalse(self.target.exists())
        self.assertEqual((self.app / u.COMMAND).read_bytes(), b"old command")
        f.inspect.assert_not_called()
