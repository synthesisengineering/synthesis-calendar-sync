"""Exercise the actual installer and filesystem exchange on disposable Macs."""

import json
import plistlib
import sys
import unittest
from unittest.mock import patch

import google_direction as g
import test_update_recovery as fixtures
import update_standalone as u


class Standalone(unittest.TestCase):
    def setUp(self):
        f = self.f = fixtures.RecoveryUpdate()
        f.setUp()
        self.addCleanup(f.doCleanups)
        self.addCleanup(f.inspect.assert_not_called)
        home = f.root.parent
        self.enterContext(patch.object(u.Path, "home", return_value=home))
        self.app = home / "Applications/Synthesis Calendar Sync Preview 2.app"
        self.other = home / "Applications/Synthesis Calendar Sync.app"
        self.link = home / ".local/bin" / u.ui.CLI
        self.link.parent.mkdir(parents=True)
        self.link.symlink_to(self.app / u.CLI)
        self.enterContext(patch.object(u.ui, "APP", self.other))

        def put(path, data):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)

        put(self.other / u.CLI, b"inactive")
        put(self.app / u.CLI, b"previous CLI")
        put(self.app / u.MODEL, b"previous classifier")
        (self.app / u.MODEL).chmod(0o755)
        pack = {file: u.paired.sha(file.encode()) for file in u.PACK_FILES}
        self.enterContext(patch.object(u, "PACK_FILES", pack))
        for file in pack:
            put(f.bins / u.PACK / file, file.encode())
        put(self.app / u.GUI, b"old desktop")
        put(self.app / u.OWNER, b"old script")
        put(self.app / u.MAC / "MacCalendarReader", b"signed reader")
        put(self.app / "Contents/_CodeSignature/CodeResources", b"signature")
        put(
            self.app / "Contents/Info.plist",
            plistlib.dumps(
                {
                    "CFBundleIdentifier": "org.synthesiswork.CalendarSync",
                    "CFBundleExecutable": u.ui.GUI,
                    "CFBundleShortVersionString": "0.1.0",
                }
            ),
        )
        put(f.bins / u.ui.CLI, b"candidate CLI")
        put(f.bins / u.MODEL.name, b"local classifier")
        owner = (u.installer.SOURCE / u.OWNER.name).read_bytes()
        put(f.bins / u.ui.GUI, b"candidate desktop" + owner)
        self.inspection = f.root / "bin/calendar-inspect"
        put(self.inspection, b"inspector")
        put(f.root / "bin" / u.ui.CLI, b"bridge")
        apple = f.root / u.paired.APP.name / u.MAC / "CalendarSyncPaired"
        put(apple, b"paired helper")

        for name in u.installer.FILES:
            data = (u.installer.SOURCE / name).read_bytes()
            put(f.root / name, b"previous guard" if name == "paired_guard.py" else data)
        baseline = {k: u.ui.digest(f.root / k) for k in u.installer.FILES}
        self.enterContext(patch.object(u, "BASELINE", baseline))
        self.enterContext(
            patch.object(u, "PREVIOUS_OWNER", u.paired.sha(b"old script"))
        )
        f.hashes = {
            "modules": baseline,
            "inspectionHash": u.ui.digest(self.inspection),
            "bridgeHash": u.paired.sha(b"bridge"),
            "appleHash": u.ui.digest(apple),
            "software": u.paired.sha(b"previous"),
        }
        f.local.update(
            f.hashes,
            group="invented",
            accounts=["one", "two", "three"],
            outboundApproval="previous consent",
        )
        routing = {
            "calendars": 3,
            "protected": [0, 1, 2],
            "revision": 0,
            "directions": [[0, 1], [0, 2], [0, 3], [1, 0], [1, 2], [2, 0], [2, 1]],
        }
        f.status["routing"] = routing
        self.coverage = {
            "protected": 7,
            "delayed": 0,
            "review": 0,
            "review_routes": [],
            "gap_minutes": 0,
            "unresolved": 0,
            "google": [
                {
                    "owned": i,
                    "missing": 0,
                    "new_duplicate_count": 0,
                    "owned_overlap_seconds": 0,
                    "return_copies": 0,
                }
                for i in range(3)
            ],
        }
        self.check = {
            "routing": routing,
            "primary": True,
            "signal": "checked",
            "generation": 6,
            "expires": 990,
            "at": 110,
            "coverage": self.coverage,
        }
        self.record()
        self.original = u.bundle(self.app)
        self.worker = u.file_pins(f.root, (*baseline, *u.MANIFESTS))
        self.helpers = u.protected(f.root, f.local)
        command = u.ui.run.side_effect

        def run(program, *args):
            if program == "/usr/bin/codesign":
                self.assertIn("--sign", args)
                self.assertNotIn(self.app, args[-1].parents)
                self.assertNotEqual(self.app, args[-1])
                return b""
            if args == ("self-check",):
                self.assertEqual(program.read_bytes(), b"local classifier")
                return b"ok"
            if args == ("--version",):
                self.assertEqual(program.read_bytes(), b"candidate CLI")
                return b"synthesis-calendar-sync 0.1.0-preview.3"
            return command(program, *args)

        u.ui.run.side_effect = run

    def record(self):
        f = self.f
        f.record()
        g.atomic(
            f.health / "peer.json",
            {"home": f.machine == "travel", "group": "invented", "check": self.check},
        )

    def rehearse(self):
        with (
            patch.object(u.recovery, "jobs") as jobs,
            patch.object(u.paired, "locked") as lock,
        ):
            result = u.upgrade(self.f.machine, self.f.bins)
        jobs.assert_not_called()
        lock.assert_not_called()
        return result

    def install(self, digest):
        return u.upgrade(self.f.machine, self.f.bins, digest)

    def unchanged(self):
        self.f.unchanged()
        self.assertEqual(u.bundle(self.app), self.original)
        self.assertEqual(u.file_pins(self.f.root, self.worker), self.worker)
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")

    def succeed(self):
        f = self.f
        digest = self.rehearse()
        self.unchanged()
        self.assertEqual(list(f.root.glob("before-standalone-*")), [])
        self.assertEqual(self.install(digest), digest)
        self.assertEqual(self.link.read_bytes(), b"candidate CLI")
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")
        self.assertEqual(
            (self.app / u.GUI).read_bytes(), (f.bins / u.ui.GUI).read_bytes()
        )
        self.assertEqual(
            (self.app / u.OWNER).read_bytes(),
            (u.installer.SOURCE / u.OWNER.name).read_bytes(),
        )
        modules = {k: u.ui.digest(u.installer.SOURCE / k) for k in u.BASELINE}
        for name, previous in zip(u.MANIFESTS, (f.hashes, f.local), strict=True):
            self.assertEqual(
                u.mesh.load(f.root / name),
                dict(
                    previous,
                    modules=modules,
                    software=digest,
                    softwareBase=u.paired.pin([self.original, self.worker]),
                ),
            )
        self.assertEqual(u.protected(f.root, f.local), self.helpers)
        for name, sha in modules.items():
            self.assertEqual(u.ui.digest(f.root / name), sha)
            self.assertEqual(u.mode(f.root / name), self.worker[name][1])
        self.install(digest)
        (backup,) = f.root.glob("before-standalone-*")
        saved = backup / "previous"
        self.assertEqual(u.bundle(saved / self.app.name), self.original)
        self.assertEqual(u.mode(backup / "sha256.json"), 0o400)
        receipt = json.loads((backup / "sha256.json").read_bytes())
        self.assertEqual(set(receipt["files"]), {*u.MANIFESTS, "paired_guard.py"})
        for name, entry in receipt["files"].items():
            self.assertEqual(entry, list(self.worker[name]))
            self.assertEqual(entry[0], u.ui.digest(saved / name))

    def test_replacement_of_signed_input_after_preview_stops_upgrade(self):
        digest = self.install(None)
        (self.app / u.CLI).write_bytes(b"different CLI")
        with self.assertRaisesRegex(Exception, "different reviewed installation"):
            self.install(digest)
        self.assertEqual((self.app / u.CLI).read_bytes(), b"different CLI")

    def test_bad_offline_edition_never_touches_installed_app(self):
        (self.f.bins / u.PACK / "tokenizer.json").write_bytes(b"wrong version")
        with self.assertRaisesRegex(Exception, "unverified model data"):
            self.install(None)
        self.assertEqual(u.bundle(self.app), self.original)

    def test_travel(self):
        self.succeed()

    def test_home(self):
        f = self.f
        f.machine = "home"
        f.local.update(device="home", access="native", automaticHandback=True)
        f.status.update(role="writer", writes=0, **self.coverage)
        self.check.update(signal="standby", coverage=None)
        self.record()
        self.worker = u.file_pins(f.root, self.worker)
        self.succeed()

    def test_requires_explicit_cli_mode_and_matching_digest(self):
        args = [
            "update_standalone.py",
            "--device",
            "travel",
            "--binaries",
            str(self.f.bins),
        ]
        with (
            patch.object(sys, "argv", args + ["--rehearse"]),
            patch("builtins.print") as out,
        ):
            u.main()
        digest = out.call_args.args[0]
        self.assertEqual(digest, self.rehearse())
        with (
            patch.object(sys, "argv", args + ["--install", "wrong"]),
            self.assertRaises(g.Halt),
        ):
            u.main()
        self.unchanged()
        with patch.object(sys, "argv", args + ["--install", digest]):
            u.main()
        self.assertEqual(self.link.read_bytes(), b"candidate CLI")

    def test_pending_stale_incomplete_conflicting_or_failed_checks_block(self):
        f = self.f
        digest = self.rehearse()
        for record, changes in (
            (f.status, {"pending": 1}),
            (f.status, {"role": "writer"}),
            (f.status, {"error": "fixture"}),
            (f.status, {"expires": 145}),
            (self.check, {"generation": 3}),
            (self.check, {"primary": False}),
            (self.check, {"signal": "pending"}),
            (self.check, {"routing": dict(self.check["routing"], revision=99)}),
            (self.check, {"at": -600}),
            (self.check["routing"], {"directions": [[0, 1]] * 7}),
            (self.coverage, {"review_routes": [[1, 0]]}),
            (self.coverage, {"google": []}),
            (self.coverage, {"protected": 6}),
            (self.coverage["google"][2], {"return_copies": 1}),
        ):
            with self.subTest(changes=changes), patch.dict(record, changes):
                self.record()
                with self.assertRaises(g.Halt):
                    self.install(digest)
                self.unchanged()
        self.record()
        f.running = True
        with self.assertRaises(g.Halt):
            self.install(digest)
        f.running = False
        with u.paired.locked([f.root]), self.assertRaises(BlockingIOError):
            self.install(digest)
        self.unchanged()

    def test_reject_retargeted_link_and_unexpected_bundle(self):
        self.link.unlink()
        alias = self.link.with_name("redirect")
        alias.symlink_to(self.app / u.CLI)
        self.link.symlink_to(alias)
        with self.assertRaises(g.Halt):
            self.rehearse()
        self.link.unlink()
        self.link.symlink_to(self.app / u.CLI)
        (self.f.bins / u.ui.GUI).write_bytes(b"stale desktop")
        with self.assertRaises(g.Halt):
            self.rehearse()
        self.unchanged()

    def test_drift_between_review_and_install(self):
        digest = self.rehearse()
        self.f.reporter.write_bytes(b"changed reporter")
        with self.assertRaises(g.Halt):
            self.install(digest)
        self.assertEqual(self.f.reporter.read_bytes(), b"changed reporter")
        self.f.reporter.write_bytes(b"old reporter")
        self.unchanged()

    def test_new_pending_report_inside_lock_refuses_exchange(self):
        f = self.f
        digest = self.rehearse()
        jobs = u.recovery.jobs
        calls = 0

        def change(local):
            nonlocal calls
            jobs(local)
            calls += 1
            if calls == 2:
                f.status["pending"] = 1
                g.atomic(f.root / "status.json", f.status)

        with patch.object(u.recovery, "jobs", change), self.assertRaises(g.Halt):
            self.install(digest)
        self.assertEqual(calls, 2)
        self.assertEqual(u.file_pins(f.root, self.worker), self.worker)
        self.assertEqual(u.bundle(self.app), self.original)

    def test_lost_exchange_reply_is_not_reversed_twice(self):
        digest = self.rehearse()
        swap = u.ui.swap
        calls = 0

        def interrupt(a, b):
            nonlocal calls
            calls += 1
            swap(a, b)
            if calls in (3, 4):
                raise OSError("lost reply")

        with (
            patch.object(u.ui, "swap", side_effect=interrupt),
            self.assertRaisesRegex(OSError, "lost reply"),
        ):
            self.install(digest)
        self.unchanged()

    def test_swap_and_readback_failures_restore_active_files(self):
        digest = self.rehearse()
        swap = u.ui.swap
        protected = u.protected
        for fail in range(1, 6):
            calls = 0

            def interrupt(a, b, fail=fail):
                nonlocal calls
                calls += 1
                if calls == fail:
                    raise OSError("injected")
                swap(a, b)

            def readback(root, local):
                if local["software"] == digest:
                    raise OSError("injected")
                return protected(root, local)

            with (
                self.subTest(step=fail),
                patch.object(u.ui, "swap", side_effect=interrupt),
                patch.object(u, "protected", side_effect=readback),
                self.assertRaisesRegex(OSError, "injected"),
            ):
                self.install(digest)
            self.unchanged()
