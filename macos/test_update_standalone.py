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

        # Retain the worker-change fault tests in addition to this release's
        # desktop-only path.
        self.enterContext(patch.object(u, "MUTABLE", ("paired_guard.py",)))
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
        # These are disposable text files. Test the real signature parser and
        # cross-checks separately, with a native signed control on macOS.
        self.identity = self.enterContext(patch.object(u.identity, "verify_upgrade"))
        self.distribution = self.enterContext(
            patch.object(u.identity, "verify_distribution")
        )
        self.ticket = self.enterContext(patch.object(u.identity, "verify_notarization"))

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

    def test_review_upgrade_preserves_open_desktop_and_uses_only_three_files(self):
        self._install_review()

    def test_guest_desktop_follows_review_without_changing_any_modules(self):
        f = self.f
        binary = f.bins / u.ui.GUI
        with self.assertRaises(g.Halt):
            u.upgrade(f.machine, binary)
        self._install_review()
        before = u.bundle(self.app)
        fixed = u.file_pins(f.root, u.BASELINE)
        info = self.app / "Contents/Info.plist"
        original_info = plistlib.loads(info.read_bytes())
        digest = u.upgrade(f.machine, binary)
        self.assertEqual(u.bundle(self.app), before)
        self.assertEqual(u.upgrade(f.machine, binary, digest), digest)
        self.assertEqual(u.upgrade(f.machine, binary, digest), digest)
        after = u.bundle(self.app)
        self.assertEqual(set(after), set(before))
        self.assertEqual(
            {k for k in before if after[k] != before[k]},
            {str(u.GUI), "Contents/Info.plist"},
        )
        self.assertEqual(
            plistlib.loads(info.read_bytes()),
            dict(original_info, NSContactsUsageDescription=u.CONTACTS_PURPOSE),
        )
        self.assertEqual(u.file_pins(f.root, u.BASELINE), fixed)
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")
        for name in u.MANIFESTS:
            self.assertEqual(u.mesh.load(f.root / name)["software"], digest)
        self.assertTrue(
            any(
                (p / "previous" / self.app.name).is_dir()
                and u.bundle(p / "previous" / self.app.name) == before
                for p in f.root.glob("before-standalone-*")
            )
        )

    def test_incompatible_identity_cannot_enter_the_installation(self):
        self._install_review()
        binary = self.f.bins / u.ui.GUI
        before = u.bundle(self.app)
        digest = u.upgrade(self.f.machine, binary)
        self.identity.side_effect = u.identity.IncompatibleIdentity("grants not proven")
        with self.assertRaises(u.identity.IncompatibleIdentity):
            u.upgrade(self.f.machine, binary, digest)
        self.assertEqual(u.bundle(self.app), before)

    def test_sealed_desktop_is_not_resigned_and_must_pass_inside_lock(self):
        self._install_review()
        binary = self.f.bins / u.ui.GUI
        before = u.bundle(self.app)
        signed = self.f.root.parent / "Sealed.app"
        with patch.object(u.identity, "sign_copy") as sign:
            u.prepare_signed(self.app, binary, signed)
            sign.assert_called_once()
            digest = u.upgrade(self.f.machine, signed)
            self.identity.side_effect = [
                None,
                None,
                u.identity.IncompatibleIdentity("identity changed"),
            ]
            with self.assertRaises(u.identity.IncompatibleIdentity):
                u.upgrade(self.f.machine, signed, digest)
            self.assertEqual(u.bundle(self.app), before)
            self.identity.side_effect = None
            self.assertEqual(u.upgrade(self.f.machine, signed, digest), digest)
            self.assertEqual(u.bundle(self.app), u.bundle(signed))
            sign.assert_called_once()
        protected = signed / u.MAC / "MacCalendarReader"
        protected.write_bytes(b"unknown helper")
        with (
            patch.object(u.identity, "same_payload", return_value=False),
            self.assertRaisesRegex(g.Halt, "helper changed"),
        ):
            u.upgrade(self.f.machine, signed)

    def test_sealed_requires_ticket_and_identical_helper_payloads_before_lock(self):
        self._install_review()
        binary = self.f.bins / u.ui.GUI
        signed = self.f.root.parent / "Signed.app"
        before = u.bundle(self.app)
        with patch.object(u.identity, "sign_copy"):
            u.prepare_signed(self.app, binary, signed)
        (signed / u.MAC / "MacCalendarReader").write_bytes(b"new signature")
        ticket = signed / "Contents/CodeResources"
        ticket.write_bytes(b"simulated ticket")
        ticket.chmod(0o644)
        failure = u.identity.IncompatibleIdentity("unverified ticket")
        with patch.object(u.identity, "same_payload", return_value=True) as payload:
            self.ticket.side_effect = failure
            with self.assertRaisesRegex(u.identity.IncompatibleIdentity, "ticket"):
                u.upgrade(self.f.machine, signed)
            payload.assert_not_called()
            self.ticket.side_effect = None
            digest = u.upgrade(self.f.machine, signed)
            payload.assert_called_once()
            self.distribution.assert_called()
            self.ticket.side_effect = [None, failure]
            with self.assertRaisesRegex(u.identity.IncompatibleIdentity, "ticket"):
                u.upgrade(self.f.machine, signed, digest)
        self.assertEqual(u.bundle(self.app), before)
        self.ticket.side_effect = None
        with (
            patch.object(u.identity, "same_payload", return_value=False),
            self.assertRaisesRegex(g.Halt, "helper changed"),
        ):
            u.upgrade(self.f.machine, signed, digest)
        self.assertEqual(u.bundle(self.app), before)

    def test_first_signing_requires_sealed_artifact_and_fresh_review_per_machine(self):
        self._install_review()
        binary = self.f.bins / u.ui.GUI
        before = u.bundle(self.app)
        original = u.file_pins(self.f.root, (*u.BASELINE, *u.MANIFESTS))
        code = "a" * 40
        with self.assertRaises(g.Halt):
            u.upgrade(self.f.machine, binary, preview_hash=code)
        with self.assertRaises(g.Halt):
            u.upgrade(self.f.machine, None, preview_hash=code)
        signed = self.f.root.parent / "Sealed.app"
        with (
            patch.object(u.identity, "sign_copy"),
            patch.object(u.identity, "team_id", return_value="A1B2C3D4E5") as team,
            patch.object(u.identity, "verify_first_signing") as transition,
        ):
            u.prepare_signed(self.app, binary, signed)
            ordinary = u.upgrade(self.f.machine, signed)
            digest = u.upgrade(self.f.machine, signed, preview_hash=code)
            self.assertNotEqual(digest, ordinary)
            with self.assertRaises(g.Halt):
                u.upgrade(self.f.machine, signed, ordinary, preview_hash=code)
            with self.assertRaises(g.Halt):
                u.upgrade(self.f.machine, signed, digest, preview_hash="b" * 40)
            team.return_value = "B2C3D4E5F6"
            with self.assertRaises(g.Halt):
                u.upgrade(self.f.machine, signed, digest, preview_hash=code)
            team.return_value = "A1B2C3D4E5"
            transition.side_effect = [
                None,
                None,
                u.identity.IncompatibleIdentity("changed under lock"),
            ]
            with self.assertRaises(u.identity.IncompatibleIdentity):
                u.upgrade(self.f.machine, signed, digest, preview_hash=code)
            self.assertEqual(u.bundle(self.app), before)
            self.assertEqual(u.file_pins(self.f.root, original), original)
            transition.side_effect = None
            transition.reset_mock()
            self.assertEqual(
                u.upgrade(self.f.machine, signed, digest, preview_hash=code), digest
            )
            self.assertEqual(transition.call_count, 3)
            for call in transition.call_args_list:
                self.assertEqual(call.args[2:], (code, "A1B2C3D4E5"))
            self.assertEqual(u.bundle(self.app), u.bundle(signed))
            self.assertEqual(
                u.file_pins(self.f.root, u.BASELINE),
                {name: original[name] for name in u.BASELINE},
            )

    def _signed_release(self):
        self._install_review()
        self.cli = self.f.bins / u.ui.CLI
        for binary in (self.app / u.CLI, self.cli):
            binary.chmod(0o755)
        self.old_ticket = self.app / "Contents/CodeResources"
        self.old_ticket.write_bytes(b"old ticket")
        self.old_ticket.chmod(0o644)
        before = u.bundle(self.app)
        candidate = self.f.root.parent / "Calendar.app"
        self.same = self.enterContext(
            patch.object(
                u.identity,
                "same_payload",
                side_effect=lambda a, b: a.read_bytes() == b.read_bytes(),
            )
        )
        with patch.object(u.identity, "sign_copy") as sign:
            u.prepare_signed(
                self.app, self.f.bins / u.ui.GUI, candidate, publisher_cli=self.cli
            )
            sign.assert_called_once()
        self.assertEqual(self.same.call_count, 2)
        self.assertEqual(u.bundle(self.app), before)
        self.assertEqual((candidate / u.CLI).read_bytes(), b"candidate CLI")
        fresh_ticket = candidate / "Contents/CodeResources"
        self.assertFalse(fresh_ticket.exists())
        fresh_ticket.write_bytes(b"new ticket")
        fresh_ticket.chmod(0o644)
        return candidate, [u.paired.pin(before), u.paired.pin(u.bundle(candidate))]

    def test_signed_release_checks_both_bundles_and_preserves_workers(self):
        candidate, pins = self._signed_release()
        args = (self.f.machine, candidate)
        workers = u.file_pins(self.f.root, u.BASELINE)
        original = u.bundle(self.app)
        with self.assertRaisesRegex(g.Halt, "helper changed"):
            u.upgrade(*args)
        for other in (pins[::-1], ["a" * 64, pins[1]], [pins[0], "b" * 64]):
            with self.assertRaisesRegex(g.Halt, "reviewed signed bundles"):
                u.upgrade(*args, cli_bundles=other)
        with self.assertRaisesRegex(g.Halt, "signed-to-signed"):
            u.upgrade(*args, cli_bundles=pins, preview_hash="a" * 40)
        with patch.object(u.paired, "locked", side_effect=AssertionError):
            digest = u.upgrade(*args, cli_bundles=pins)
        with self.assertRaisesRegex(g.Halt, "different reviewed installation"):
            u.upgrade(*args, "f" * 64, cli_bundles=pins)
        self.assertEqual(u.bundle(self.app), original)
        self.assertEqual(u.upgrade(*args, digest, cli_bundles=pins), digest)
        with patch.object(u.paired, "locked", side_effect=AssertionError):
            self.assertEqual(u.upgrade(*args, digest, cli_bundles=pins), digest)
        self.assertEqual(u.bundle(self.app), u.bundle(candidate))
        (saved,) = self.f.root.glob("before-standalone-*/previous/" + self.app.name)
        self.assertEqual(u.bundle(saved), original)
        self.assertEqual(u.file_pins(self.f.root, u.BASELINE), workers)
        self.assertEqual(u.protected(self.f.root, self.f.local), self.helpers)
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")

    def test_signed_cli_update_rejects_reader_or_model_and_unverified_ticket(self):
        candidate, pins = self._signed_release()
        args = (self.f.machine, candidate)
        before = u.bundle(self.app)
        with patch.object(u.paired, "locked", side_effect=AssertionError):
            for tool in (u.MODEL, u.READER):
                original = (candidate / tool).read_bytes()
                (candidate / tool).write_bytes(b"replaced")
                with self.assertRaisesRegex(g.Halt, "reviewed signed bundles"):
                    u.upgrade(*args, cli_bundles=pins)
                with self.assertRaisesRegex(g.Halt, "helper changed"):
                    u.upgrade(
                        *args, cli_bundles=[pins[0], u.paired.pin(u.bundle(candidate))]
                    )
                (candidate / tool).write_bytes(original)
            self.ticket.side_effect = u.identity.IncompatibleIdentity("missing ticket")
            with self.assertRaisesRegex(
                u.identity.IncompatibleIdentity, "missing ticket"
            ):
                u.upgrade(*args, cli_bundles=pins)
        self.assertEqual(u.bundle(self.app), before)

    def test_bad_publisher_input_cannot_produce_an_upgrade(self):
        self._install_review()
        output = self.f.root.parent / "Invalid.app"
        args = (self.app, self.f.bins / u.ui.GUI, output)
        cli = self.f.bins / u.ui.CLI
        cli.chmod(0o755)
        before = u.bundle(self.app)
        with patch.object(u.identity, "sign_copy") as sign:
            with self.assertRaisesRegex(g.Halt, "release CLI"):
                u.prepare_signed(*args, publisher_cli=self.app / u.CLI)
            sign.assert_not_called()
            with (
                patch.object(u.identity, "same_payload", return_value=False),
                self.assertRaisesRegex(g.Halt, "signed executable"),
            ):
                u.prepare_signed(*args, publisher_cli=cli)
        self.assertFalse(output.exists())
        self.assertEqual(u.bundle(self.app), before)

    def _preview_tools(self):
        self._install_review()
        signed = self.f.root.parent / "Publisher.app"
        for path in (u.CLI, u.READER):
            (self.app / path).chmod(0o755)
        with patch.object(u.identity, "sign_copy"):
            u.prepare_signed(self.app, self.f.bins / u.ui.GUI, signed)
        (signed / u.CLI).write_bytes(b"candidate CLI")
        (signed / u.READER).write_bytes(b"candidate reader")
        self.enterContext(
            patch.object(u.identity, "team_id", return_value="A1B2C3D4E5")
        )
        self.enterContext(patch.object(u.identity, "verify_first_signing"))
        self.payload = self.enterContext(
            patch.object(u.identity, "same_payload", return_value=False)
        )
        self.reader_result = b'{"self_check": true}'
        normal = u.ui.run.side_effect

        def run(program, *args):
            if args == ("self-check",) and program.name == u.READER.name:
                self.assertNotIn(self.app, program.parents)
                self.assertEqual(program.read_bytes(), b"candidate reader")
                return self.reader_result
            return normal(program, *args)

        u.ui.run.side_effect = run
        return signed, [u.paired.pin(u.bundle(p)) for p in (self.app, signed)]

    def test_two_reviewed_preview_tools_upgrade_only_in_pinned_first_transition(self):
        signed, pins = self._preview_tools()
        args = (self.f.machine, signed)
        before = u.bundle(self.app)
        workers = u.file_pins(self.f.root, u.BASELINE)
        with self.assertRaisesRegex(g.Halt, "sealed first signing"):
            u.upgrade(*args, tool_bundles=pins)
        with self.assertRaisesRegex(g.Halt, "helper changed"):
            u.upgrade(*args, preview_hash="a" * 40)
        for wrong in ([pins[1], pins[1]], [pins[0], pins[0]], pins[::-1]):
            with self.assertRaisesRegex(g.Halt, "reviewed preview"):
                u.upgrade(*args, preview_hash="a" * 40, tool_bundles=wrong)
        options = {"preview_hash": "a" * 40, "tool_bundles": pins}
        digest = u.upgrade(*args, **options)
        self.assertEqual(u.bundle(self.app), before)
        self.reader_result = b'{"self_check": false}'
        with self.assertRaisesRegex(g.Halt, "tool check failed"):
            u.upgrade(*args, digest, **options)
        self.reader_result = b'{"self_check": true}'
        with self.assertRaisesRegex(g.Halt, "different reviewed installation"):
            u.upgrade(*args, "0" * 64, **options)
        self.assertEqual(u.bundle(self.app), before)
        self.assertEqual(u.upgrade(*args, digest, **options), digest)
        self.assertEqual(u.bundle(self.app), u.bundle(signed))
        self.assertEqual(u.file_pins(self.f.root, u.BASELINE), workers)
        self.assertEqual(self.helpers, u.protected(self.f.root, self.f.local))
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")
        (previous,) = self.f.root.glob("before-standalone-*/previous/" + self.app.name)
        self.assertEqual(u.bundle(previous), before)
        with self.assertRaisesRegex(g.Halt, "reviewed preview"):
            u.upgrade(*args, digest, **options)

    def test_two_tool_migration_still_checks_model_ticket_modes_and_both_copies(self):
        signed, pins = self._preview_tools()
        before = u.bundle(self.app)
        args = (self.f.machine, signed)
        options = {"preview_hash": "a" * 40, "tool_bundles": pins}
        self.ticket.side_effect = u.identity.IncompatibleIdentity("unverified ticket")
        with self.assertRaisesRegex(u.identity.IncompatibleIdentity, "ticket"):
            u.upgrade(*args, **options)
        self.ticket.side_effect = None
        digest = u.upgrade(*args, **options)
        for path in (signed / u.READER, self.app / u.CLI):
            content = path.read_bytes()
            path.write_bytes(content + b"changed")
            with self.assertRaisesRegex(g.Halt, "reviewed preview"):
                u.upgrade(*args, digest, **options)
            path.write_bytes(content)
        (signed / u.CLI).chmod(0o700)
        pins[1] = u.paired.pin(u.bundle(signed))
        with self.assertRaisesRegex(g.Halt, "unexpected preview tool migration"):
            u.upgrade(*args, **options)
        (signed / u.CLI).chmod(0o755)
        (signed / u.MODEL).write_bytes(b"another classifier")
        pins[1] = u.paired.pin(u.bundle(signed))
        with self.assertRaisesRegex(g.Halt, "helper changed"):
            u.upgrade(*args, **options)
        self.payload.assert_called_once()
        self.assertEqual(u.bundle(self.app), before)

    def test_guest_desktop_rejects_a_different_editor(self):
        self._install_review()
        binary = self.f.bins / u.ui.GUI
        binary.write_bytes(b"unrelated desktop")
        original = u.bundle(self.app)
        with self.assertRaisesRegex(g.Halt, "guest editor"):
            u.upgrade(self.f.machine, binary)
        self.assertEqual(u.bundle(self.app), original)

    def _install_review(self):
        f = self.f
        guard = "paired_guard.py"
        (self.app / u.OWNER).write_bytes(
            (u.installer.SOURCE / u.OWNER.name).read_bytes()
        )
        self.enterContext(
            patch.object(u, "PREVIOUS_OWNER", u.ui.digest(self.app / u.OWNER))
        )
        for name in u.PACK_FILES:
            dest = self.app / u.OWNER.parent / u.PACK / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(name.encode())
            dest.chmod(0o644)
        for doc in (f.hashes, f.local):
            doc.update(softwareBase=u.paired.sha(b"initial"))
        self.record()
        app_before = u.bundle(self.app)
        original = u.file_pins(f.root, (*u.BASELINE, *u.MANIFESTS))
        inode = self.app.stat().st_ino
        with patch.object(u, "stage_app", side_effect=AssertionError):
            digest = u.upgrade(f.machine, None)
            self.assertEqual(u.file_pins(f.root, original), original)
            self.assertEqual(u.upgrade(f.machine, None, digest), digest)
            self.assertEqual(u.upgrade(f.machine, None, digest), digest)
        self.assertEqual(self.app.stat().st_ino, inode)
        self.assertEqual(u.bundle(self.app), app_before)
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")
        self.assertEqual(
            u.ui.digest(f.root / guard), u.ui.digest(u.installer.SOURCE / guard)
        )
        changed = {guard, *u.MANIFESTS}
        self.assertEqual(
            {k for k, v in u.file_pins(f.root, original).items() if v != original[k]},
            changed,
        )
        (backup,) = f.root.glob("before-standalone-*")
        self.assertEqual({p.name for p in (backup / "previous").iterdir()}, changed)
        self.assertEqual(
            u.file_pins(backup / "previous", changed), {k: original[k] for k in changed}
        )
        for key in u.MANIFESTS:
            self.assertEqual(
                u.mesh.load(f.root / key)["modules"][guard], u.ui.digest(f.root / guard)
            )

    def test_desktop_upgrade_pins_every_module_and_repeat_is_read_only(self):
        f = self.f
        self.enterContext(patch.object(u, "MUTABLE", ()))
        with self.assertRaises(g.Halt):
            self.rehearse()
        guard = "paired_guard.py"
        (f.root / guard).write_bytes((u.installer.SOURCE / guard).read_bytes())
        (self.app / u.OWNER).write_bytes(
            (u.installer.SOURCE / u.OWNER.name).read_bytes()
        )
        self.enterContext(
            patch.object(u, "PREVIOUS_OWNER", u.ui.digest(self.app / u.OWNER))
        )
        for name in u.PACK_FILES:
            dest = self.app / u.OWNER.parent / u.PACK / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(name.encode())
            dest.chmod(0o644)
        modules = {k: u.ui.digest(f.root / k) for k in u.BASELINE}
        self.enterContext(patch.object(u, "BASELINE", modules))
        for doc in (f.hashes, f.local):
            doc.update(modules=modules, softwareBase=u.paired.sha(b"initial"))
        self.record()
        original = u.file_pins(f.root, modules)
        digest = self.rehearse()
        self.assertEqual(self.install(digest), digest)
        self.assertEqual(self.install(digest), digest)
        self.assertEqual(u.file_pins(f.root, modules), original)
        (backup,) = f.root.glob("before-standalone-*")
        self.assertEqual(
            set(json.loads((backup / "sha256.json").read_bytes())["files"]),
            set(u.MANIFESTS),
        )
        self.assertEqual((self.other / u.CLI).read_bytes(), b"inactive")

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
