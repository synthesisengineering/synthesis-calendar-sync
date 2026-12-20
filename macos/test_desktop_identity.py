"""No provider, credentials, registration, existing bundle or grant access."""

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import desktop_identity as identity


class DesktopIdentity(unittest.TestCase):
    def test_mutual_requirements_and_independent_team_check(self):
        with (
            patch.dict(os.environ, CALENDAR_MAC_TEAM_ID="A1B2C3D4E5"),
            patch.object(identity, "requirement", side_effect=["old-rule", "new-rule"]),
            patch.object(identity, "requires") as check,
        ):
            identity.verify_upgrade("previous", "candidate")
            calls = [c.args for c in check.call_args_list]
            self.assertEqual(
                calls[-2:], [("candidate", "old-rule"), ("previous", "new-rule")]
            )
            self.assertEqual([c[0] for c in calls[:2]], ["previous", "candidate"])
            for _, rule in calls[:2]:
                for match in (
                    "A1B2C3D4E5",
                    identity.APP_ID,
                    "anchor apple generic",
                    "100.6.1.13",
                ):
                    self.assertIn(match, rule)

    def test_one_time_transition_checks_both_signatures_and_the_exact_preview(self):
        code = "a" * 40
        team = "A1B2C3D4E5"
        old = f'cdhash H"{code}"'
        new = "stable-developer-id-rule"
        preview = f"Signature=adhoc\nCDHash={code}\nTeamIdentifier=not set\n"
        signed = f"TeamIdentifier={team}\nCodeDirectory v=20500 flags=0x10000(runtime) hashes=123\nTimestamp=Dec 19\n"

        def run(
            previous=old,
            replacement=new,
            source=preview,
            target=signed,
            pin=code,
            expected_team=team,
        ):
            with (
                patch.dict(os.environ, CALENDAR_MAC_TEAM_ID=team),
                patch.object(
                    identity, "requirement", side_effect=[previous, replacement]
                ),
                patch.object(
                    identity, "codesign", side_effect=[source.encode(), target.encode()]
                ),
                patch.object(identity, "requires") as validate,
            ):
                identity.verify_first_signing("previous", "new", pin, expected_team)
                return [call.args for call in validate.call_args_list]

        calls = run()
        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0][0], "new")
        for expected in (team, identity.APP_ID, "anchor apple generic", "100.6.1.13"):
            self.assertIn(expected, calls[0][1])
        self.assertEqual(calls[1], ("new", new))
        for changes in (
            {"pin": ""},
            {"pin": "b" * 40},
            {"expected_team": "B2C3D4E5F6"},
            {"previous": new},
            {"previous": old + " or always"},
            {"source": preview.replace(code, "c" * 40)},
            {"source": preview.replace("adhoc", "other")},
            {"source": preview.replace("not set", team)},
            {"replacement": old},
            {"target": signed.replace(team, "B2C3D4E5F6")},
            {"target": signed.replace("Timestamp", "Signed Time")},
            {"target": signed.replace("runtime", "adhoc")},
        ):
            with (
                self.subTest(case=changes),
                self.assertRaises(identity.IncompatibleIdentity),
            ):
                run(**changes)

    def test_only_timestamped_signing_waits_for_interactive_keychain_access(self):
        for args, limit, error in (
            (("--force", "--sign", "sample", "--timestamp", "app"), 900, "Signing"),
            (("--verify", "--strict", "app"), 90, "verification"),
            (("--remove-signature", "copy"), 90, "verification"),
            (("--display", "-r-", "app"), 90, "verification"),
        ):
            with (
                self.subTest(action=args[0]),
                patch.object(
                    identity.subprocess,
                    "run",
                    side_effect=subprocess.TimeoutExpired(args, limit),
                ) as execute,
                self.assertRaisesRegex(identity.IncompatibleIdentity, error),
            ):
                identity.codesign(*args)
            self.assertEqual(execute.call_args.kwargs["timeout"], limit)
            self.assertIs(execute.call_args.kwargs["stdin"], subprocess.DEVNULL)

    def test_nested_signatures_precede_bundle_and_are_checked_independently(self):
        team = "A1B2C3D4E5"
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.dict(
                os.environ,
                CALENDAR_MAC_TEAM_ID=team,
                CALENDAR_MAC_APP_IDENTITY="d" * 40,
            ),
            patch.object(identity, "codesign") as sign,
            patch.object(identity, "requirement", return_value="stable") as rule,
            patch.object(identity, "requires") as validate,
            patch.object(identity, "runtime") as hardened,
        ):
            app = Path(tmp).resolve() / "Calendar.app"
            directory = app / "Contents/MacOS"
            directory.mkdir(parents=True)
            for name in (*identity.EMBEDDED, identity.EXECUTABLE):
                executable = directory / name
                executable.write_bytes(b"invented")
                executable.chmod(0o755)
            identity.sign_copy(app)
            parts = [
                (directory / name, ident) for name, ident in identity.EMBEDDED.items()
            ] + [(app, identity.APP_ID)]
            self.assertEqual([c.args for c in rule.call_args_list], parts)
            self.assertEqual(
                [c.args for c in hardened.call_args_list], [(p, team) for p, _ in parts]
            )
            for call, (path, identifier) in zip(
                sign.call_args_list, parts, strict=True
            ):
                self.assertEqual(call.args[-1], path)
                for required in ("--timestamp", "runtime", identifier):
                    self.assertIn(required, call.args)
                self.assertNotIn("--deep", call.args)
            self.assertEqual(validate.call_count, 8)
            for i, (path, identifier) in enumerate(parts):
                checked, expression = validate.call_args_list[i * 2].args
                self.assertEqual(checked, path)
                self.assertIn(identifier, expression)
                self.assertIn(team, expression)
            rule.side_effect = ["stable", "cdhash identity"]
            with self.assertRaisesRegex(
                identity.IncompatibleIdentity, "build-specific"
            ):
                identity.verify_distribution(app)
            (directory / "Unlisted").symlink_to(directory / identity.EXECUTABLE)
            with self.assertRaisesRegex(identity.IncompatibleIdentity, "layout"):
                identity.sign_copy(app)
            self.assertEqual(sign.call_count, 4)

    def test_staple_and_system_assessment_are_both_required(self):
        ok, failed = (subprocess.CompletedProcess([], status) for status in (0, 1))
        with patch.object(subprocess, "run", side_effect=[ok, ok]) as run:
            identity.verify_notarization("Sample.app")
            self.assertIn("stapler", run.call_args_list[0].args[0])
            self.assertIn("--assess", run.call_args_list[1].args[0])
        for outcomes in (
            [failed],
            [ok, failed],
            [OSError()],
            [ok, subprocess.TimeoutExpired("spctl", 90)],
        ):
            with (
                patch.object(subprocess, "run", side_effect=outcomes),
                self.assertRaises(identity.IncompatibleIdentity),
            ):
                identity.verify_notarization("Sample.app")

    def test_no_implicit_signer_and_no_downgrade(self):
        with (
            patch.dict(os.environ, {}, clear=True),
            patch.object(identity, "codesign") as sign,
        ):
            with self.assertRaises(identity.IncompatibleIdentity):
                identity.sign_copy(Path("sample.app"))
            sign.assert_not_called()
        with (
            patch.dict(
                os.environ,
                CALENDAR_MAC_TEAM_ID="A1B2C3D4E5",
                CALENDAR_MAC_APP_IDENTITY="-",
            ),
            self.assertRaises(identity.IncompatibleIdentity),
        ):
            identity.sign_copy(Path("sample.app"))
        for rules in [("cdhash old", "new"), ("old", "cdhash new")]:
            with (
                patch.object(identity, "requirement", side_effect=rules),
                self.assertRaises(identity.IncompatibleIdentity),
            ):
                identity.verify_upgrade("previous", "candidate")

    @unittest.skipUnless(sys.platform == "darwin", "requires the Mac signing tools")
    def test_guest_operations_use_noninteractive_authentication(self):
        with tempfile.TemporaryDirectory() as temp:
            test = Path(temp) / "guest-access"
            subprocess.run(
                [
                    "xcrun",
                    "clang",
                    "-Werror",
                    "-fobjc-arc",
                    "-fblocks",
                    "-framework",
                    "Security",
                    "-framework",
                    "Foundation",
                    "-framework",
                    "Contacts",
                    "-framework",
                    "LocalAuthentication",
                    Path(__file__).with_name("GuestAccessTests.m"),
                    "-o",
                    test,
                ],
                check=True,
            )
            result = subprocess.run([test], capture_output=True, check=True)
            self.assertIn(b"30 noninteractive", result.stdout)

    @unittest.skipUnless(sys.platform == "darwin", "requires the Mac signing tools")
    def test_signatures_crossing_a_page_boundary_preserve_only_identical_code(self):
        import shutil

        with tempfile.TemporaryDirectory() as tmp:
            original, signed, other = (Path(tmp) / n for n in ("a", "b", "c"))
            for path, value in ((original, 1), (other, 2)):
                subprocess.run(
                    ["xcrun", "clang", "-x", "c", "-", "-o", path],
                    input=f"int main(void) {{ return {value}; }}".encode(),
                    check=True,
                    capture_output=True,
                )
            shutil.copy2(original, signed)
            for path in (original, signed, other):
                # A large ad hoc identifier exercises the page growth of a
                # timestamped Developer ID envelope without touching Keychain.
                name = "example.test" if path == original else "example." + "a" * 32768
                identity.codesign(
                    "--force",
                    "--sign",
                    "-",
                    "--timestamp=none",
                    "--identifier",
                    name,
                    "--options",
                    "runtime",
                    path,
                )
            before = [p.read_bytes() for p in (original, signed, other)]
            self.assertGreater(len(before[1]) - len(before[0]), 16384)
            self.assertTrue(identity.same_payload(original, signed))
            self.assertTrue(identity.same_payload(signed, original))
            self.assertFalse(identity.same_payload(original, other))
            self.assertEqual(
                before, [p.read_bytes() for p in (original, signed, other)]
            )

    @unittest.skipUnless(sys.platform == "darwin", "requires the Mac signing tools")
    def test_native_unchanged_control_and_changed_adhoc_code(self):
        import shutil

        with tempfile.TemporaryDirectory() as temp:
            base = Path(temp)
            programs = [base / "original", base / "copy", base / "changed"]
            for source, output in zip(
                ["/usr/bin/true", "/usr/bin/false"], programs[::2], strict=True
            ):
                shutil.copyfile(source, output)
                output.chmod(0o700)
                subprocess.run(
                    [
                        identity.CODESIGN,
                        "--force",
                        "--sign",
                        "-",
                        "--timestamp=none",
                        "--identifier",
                        identity.APP_ID,
                        output,
                    ],
                    capture_output=True,
                    check=True,
                )
            shutil.copy2(programs[0], programs[1])
            identity.codesign(
                "--force",
                "--sign",
                "-",
                "--timestamp=none",
                "--identifier",
                identity.APP_ID + ".Reader",
                "--options",
                "runtime",
                programs[1],
            )
            self.assertTrue(identity.same_payload(programs[0], programs[1]))
            self.assertFalse(identity.same_payload(programs[0], programs[2]))
            self.assertNotEqual(programs[0].read_bytes(), programs[1].read_bytes())
            shutil.copy2(programs[0], programs[1])
            rule = identity.requirement(programs[0])
            self.assertIn("cdhash", rule)
            identity.requires(programs[1], rule)
            with self.assertRaises(identity.IncompatibleIdentity):
                identity.requires(programs[2], rule)
            with self.assertRaises(identity.IncompatibleIdentity):
                identity.verify_upgrade(programs[0], programs[2])
            # macOS system tools can be universal binaries with several cdhash
            # clauses. The installed previews are single-architecture bundles.
            preview = base / "thin-preview"
            subprocess.run(
                ["xcrun", "clang", "-x", "c", "-", "-o", preview],
                input=b"int main(void) { return 0; }\n",
                capture_output=True,
                check=True,
            )
            identity.codesign(
                "--force",
                "--sign",
                "-",
                "--timestamp=none",
                "--identifier",
                identity.APP_ID,
                preview,
            )
            code = identity.requirement(preview).split('"')[1]
            with (
                patch.dict(os.environ, CALENDAR_MAC_TEAM_ID="A1B2C3D4E5"),
                self.assertRaisesRegex(identity.IncompatibleIdentity, "build-specific"),
            ):
                identity.verify_first_signing(preview, programs[2], code, "A1B2C3D4E5")
