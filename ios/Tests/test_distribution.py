"""Check the simulator inventory and exported app without signing or a developer account."""

import hashlib
import json
import os
import plistlib
import runpy
import subprocess
import sys
import tempfile
import unittest
import zipfile
from datetime import datetime
from pathlib import Path
from unittest.mock import patch

from simulators import main as create_simulators
from simulators import templates

ROOT = Path(__file__).resolve().parents[2]
RUNTIME = "com.apple.CoreSimulator.SimRuntime.iOS-"


def device(name):
    return {
        "name": name,
        "deviceTypeIdentifier": "com.apple.CoreSimulator.SimDeviceType."
        + name.replace(" ", "-"),
        "isAvailable": True,
    }


class DeviceTests(unittest.TestCase):
    def test_matching_sdk_includes_device_specific_duo_image(self):
        phone = device("iPhone 18 Pro")
        pad = device("iPad Pro 13-inch")
        duo = device("iPhone Duo")
        images = {
            RUNTIME + "27-0": [phone, pad],
            RUNTIME + "27-1": [duo],
            RUNTIME + "27-2": [phone, pad],
            RUNTIME + "27-2-iPhone19-4": [duo],
        }
        for family, key, suffix in [
            ("iPhone", "DEVICE", "27-2"),
            ("PAD", "PAD", "27-2"),
            ("DUO", "DUO", "27-2-iPhone19-4"),
        ]:
            with self.subTest(family=family):
                selected = templates(images, (27, 2), family, match_sdk=True)
                self.assertEqual(selected[key][1], RUNTIME + suffix)

    def test_matching_sdk_refuses_older_or_unavailable_simulator(self):
        images = {
            RUNTIME + "27-0": [device("iPad Air")],
            RUNTIME + "27-1": [dict(device("iPad Pro"), isAvailable=False)],
            RUNTIME + "27-2": [device("iPad Pro")],
        }
        with self.assertRaisesRegex(ValueError, r"PAD for iOS 27\.1 SDK"):
            templates(images, (27, 1), "PAD", match_sdk=True)

    def test_each_job_selects_just_its_own_family(self):
        runtime = RUNTIME + "27-3"
        all_devices = [
            device("iPhone 18 Pro"),
            device("iPhone Duo"),
            device("iPad Pro"),
        ]
        for family, key in [("iPhone", "DEVICE"), ("DUO", "DUO"), ("PAD", "PAD")]:
            with self.subTest(family=family):
                selected = templates({runtime: all_devices}, (27, 3), family)
                self.assertEqual(list(selected), [key])

    def test_package_runner_needs_only_a_conventional_phone(self):
        runtime = RUNTIME + "27-3"
        phone = device("iPhone 18 Pro")
        self.assertEqual(
            templates({runtime: [phone]}, (27, 3), "iPhone"),
            {"DEVICE": (phone["deviceTypeIdentifier"], runtime)},
        )
        with self.assertRaisesRegex(ValueError, "Missing simulator families: DEVICE"):
            templates({runtime: [device("iPhone Duo")]}, (27, 3), "iPhone")

    def test_create_preserves_simctl_destination_identifiers(self):
        # Xcode matches the destination string, even when the UUIDs are equal.
        inventory = {
            "devices": {
                RUNTIME + "27-3": [
                    device("iPhone 18 Pro"),
                    device("iPhone Duo"),
                    device("iPad Pro"),
                ]
            }
        }
        identifiers = [
            "ABCDEF12-3456-4789-8123-456789ABCDEF",
            "edcba012-3456-4789-8123-456789abcdef",
            "ABCDeF12-3456-4789-8123-000000000000",
        ]
        with tempfile.TemporaryDirectory() as folder:
            output = Path(folder) / "devices.env"
            env = {
                "GITHUB_ENV": str(output),
                "GITHUB_RUN_ID": "42",
                "GITHUB_RUN_ATTEMPT": "1",
            }
            responses = ["27.3", json.dumps(inventory)] + [
                s + "\n" for s in identifiers
            ]
            with (
                patch.dict(os.environ, env),
                patch("simulators.subprocess.check_output", side_effect=responses),
            ):
                create_simulators()
            expected = dict(zip(("DEVICE", "DUO", "PAD"), identifiers))
            self.assertEqual(
                dict(line.split("=") for line in output.read_text().splitlines()),
                expected,
            )

    def test_different_runtimes_share_a_build(self):
        devices = {
            RUNTIME + "27-0": [device("iPhone 18 Pro"), device("iPad Air")],
            RUNTIME + "27-1": [device("iPhone Duo")],
            RUNTIME + "27-2": [
                device("iPhone Duo"),
                device("iPad mini"),
                device("iPhone 17"),
            ],
        }
        pair = templates(devices, (27, 1))
        self.assertEqual(pair["DUO"][1], RUNTIME + "27-1")
        self.assertEqual(pair["PAD"][1], RUNTIME + "27-0")
        self.assertEqual(pair["DEVICE"][1], RUNTIME + "27-0")
        self.assertTrue(
            all(t[1] == RUNTIME + "27-2" for t in templates(devices, (27, 2)).values())
        )

    def test_prioritizes_listing_displays_without_losing_foldable(self):
        types = [
            device(name)
            for name in [
                "iPhone 18 Pro",
                "iPhone Duo",
                "iPad mini",
                "iPhone 18 Pro Max",
                "iPad Pro 13-inch (M5)",
                "iPad Air 13-inch (M4)",
            ]
        ]
        for order in (types, list(reversed(types))):
            result = templates({RUNTIME + "27-3": order}, (27, 3))
            self.assertTrue(result["DEVICE"][0].endswith(".iPhone-18-Pro"))
            self.assertIn("iPad-Pro-13-inch", result["PAD"][0])
            self.assertIn("iPhone-Duo", result["DUO"][0])

    def test_missing_device_is_never_substituted(self):
        devices = [device("iPhone 17"), device("iPhone Duo"), device("iPad Pro")]
        for missing in range(len(devices)):
            inventory = [
                dict(row, isAvailable=i != missing) for i, row in enumerate(devices)
            ]
            with self.assertRaises(ValueError):
                templates({RUNTIME + "27-2": inventory}, (27, 2))

    def test_profile_keeps_issued_identifier_for_archive_and_export(self):
        profile = runpy.run_path(str(ROOT / "packaging/ios_release.py"))["profile"]
        team, bundle = "EXAMPLE001", "org.example.calendar"
        cert = b"Invented test certificate"
        fingerprint = hashlib.sha1(cert).hexdigest().upper()
        data = {
            "ApplicationIdentifierPrefix": [team],
            "TeamIdentifier": [team],
            "Platform": ["iOS"],
            "Entitlements": {
                "application-identifier": f"{team}.{bundle}",
                "com.apple.developer.team-identifier": team,
            },
            "DeveloperCertificates": [cert],
            "ExpirationDate": datetime(2099, 1, 1),
        }
        with (
            tempfile.TemporaryDirectory() as temp,
            patch(
                "subprocess.check_output",
                return_value=f'1) {fingerprint} "Apple Distribution: Example"',
            ),
        ):
            folder = Path(temp)
            src, options = folder / "profile", folder / "options"
            identifier = "a609ce71-81db-4b22-a0ea-b9f33a425aa9"
            for issued in (identifier, identifier.upper()):
                env = folder / (issued + ".env")
                with patch.dict(
                    os.environ,
                    IOS_TEAM_ID=team,
                    IOS_BUNDLE_ID=bundle,
                    GITHUB_OUTPUT=str(env),
                ):
                    src.write_bytes(plistlib.dumps(data | {"UUID": issued}))
                    profile(src, "invented", options)
                    self.assertEqual(
                        plistlib.loads(options.read_bytes())["provisioningProfiles"][
                            bundle
                        ],
                        issued,
                    )
                    self.assertIn("profile=" + issued, env.read_text().splitlines())
                    src.write_bytes(
                        plistlib.dumps(data | {"UUID": issued.replace("-", "")})
                    )
                    with self.assertRaisesRegex(ValueError, "profile UUID"):
                        profile(src, "invented", options)

    def test_listing_exports_only_named_captures_from_one_device(self):
        release = runpy.run_path(str(ROOT / "packaging/ios_release.py"))
        export = release["export_screens"]
        with tempfile.TemporaryDirectory() as temporary:
            folder = Path(temporary)
            items = []
            for key in (
                "overview",
                "detail",
                "hourly",
                "month",
                "week",
                "agenda",
                "system",
            ):
                path = folder / (key + ".png")
                path.write_bytes(key.encode())
                items.append(
                    {
                        "exportedFileName": path.name,
                        "suggestedHumanReadableName": f"calendar-{key}_0_abc.png",
                    }
                )

            def record(entries):
                (folder / "manifest.json").write_text(
                    json.dumps([{"attachments": entries}])
                )

            record(items)
            with (
                patch("subprocess.check_output") as properties,
                patch("builtins.print"),
            ):
                for family, width, height in [
                    ("iphone", 1206, 2622),
                    ("ipad", 2752, 2064),
                    ("duo", 2007, 2853),
                ]:
                    props = f"  format: png\n  pixelWidth: {width}\n  pixelHeight: {height}\n  hasAlpha: no\n"
                    properties.return_value = props
                    output = folder / family
                    export(folder, family, output)
                    self.assertEqual(len(list(output.glob("*.png"))), 6)
                    self.assertEqual(
                        (output / "01-overview.png").read_bytes(), b"overview"
                    )
                    self.assertNotIn("system", (output / "SHA256SUMS").read_text())
                    with self.assertRaises(FileExistsError):
                        export(folder, family, output)
                rejected = folder / "rejected"
                with self.assertRaisesRegex(ValueError, "Unexpected iphone"):
                    export(folder, "iphone", rejected)
                rgba = props.replace("hasAlpha: no", "hasAlpha: yes")
                properties.side_effect = [rgba, "False"]
                with patch("subprocess.run") as reduce_png:
                    with self.assertRaisesRegex(ValueError, "opaque PNG"):
                        export(folder, "duo", rejected)
                    self.assertFalse(rejected.exists())

                    def reduce_copy(command, *, check, capture_output=False):
                        self.assertTrue(check)
                        if command[1] == "compare":
                            self.assertEqual(command[2:4], ["-metric", "AE"])
                            return
                        self.assertEqual(command[2:4], ["-alpha", "off"])
                        Path(command[-1].removeprefix("PNG24:")).write_bytes(
                            b"rgb-" + command[1].read_bytes()
                        )

                    reduce_png.side_effect = reduce_copy
                    properties.side_effect = [rgba, "True", props] * 6
                    export(folder, "duo", folder / "reduced")
                    self.assertEqual(
                        (folder / "reduced/01-overview.png").read_bytes(),
                        b"rgb-overview",
                    )
                    self.assertEqual(
                        (folder / "overview.png").read_bytes(), b"overview"
                    )
                    properties.side_effect = [
                        rgba,
                        "True",
                        props.replace("2853", "2852"),
                    ]
                    with self.assertRaisesRegex(ValueError, "opaque PNG"):
                        export(folder, "duo", rejected)
                    properties.side_effect = None
                properties.return_value = props
                for entries, reason in [
                    (items[1:], "Missing"),
                    (items + items[:1], "Ambiguous"),
                    (
                        [items[0] | {"exportedFileName": "../other.png"}],
                        "direct attachment",
                    ),
                ]:
                    record(entries)
                    with self.assertRaisesRegex(ValueError, reason):
                        export(folder, "duo", rejected)
                self.assertFalse(rejected.exists())

    def test_archive_requires_both_families_and_resizable_windows(self):
        info = plistlib.loads((ROOT / "ios/Generated/Info.plist").read_bytes())
        info.update(
            CFBundleIdentifier="invalid.example.calendar",
            CFBundleShortVersionString="1.0.0",
            CFBundleVersion="1",
            CFBundleSupportedPlatforms=["iPhoneOS"],
            UIDeviceFamily=[1, 2],
            DTSDKName="iphoneos27.1",
        )
        with tempfile.TemporaryDirectory() as private:
            path = Path(private) / "invented.ipa"
            manifest = plistlib.loads(
                (ROOT / "ios/Sources/App/PrivacyInfo.xcprivacy").read_bytes()
            )
            for change, failure in [
                ({}, ""),
                ({"manifest": None}, "one app privacy manifest"),
                ({"manifest": manifest | {"NSPrivacyTracking": True}}, "on-device"),
                (
                    {"manifest": manifest | {"NSPrivacyAccessedAPITypes": []}},
                    "on-device",
                ),
                ({"NSCalendarsFullAccessUsageDescription": ""}, "calendar access"),
                ({"ITSAppUsesNonExemptEncryption": True}, "export declarations"),
                ({"UIDeviceFamily": [1]}, "include iPhone and iPad"),
                ({"UIDeviceFamily": [2]}, "include iPhone and iPad"),
                ({"DTSDKName": "iphoneos27.0"}, "iPhone Duo display"),
                ({"UIRequiresFullScreen": True}, "window orientations"),
                (
                    {
                        "UISupportedInterfaceOrientations~ipad": info[
                            "UISupportedInterfaceOrientations"
                        ]
                    },
                    "window orientations",
                ),
            ]:
                with self.subTest(change=change):
                    privacy = change.pop("manifest", manifest)
                    with zipfile.ZipFile(path, "w") as archive:
                        if privacy is not None:
                            archive.writestr(
                                "Payload/Fixture.app/PrivacyInfo.xcprivacy",
                                plistlib.dumps(privacy),
                            )
                        archive.writestr(
                            "Payload/Fixture.app/Info.plist",
                            plistlib.dumps(info | change),
                        )
                    result = subprocess.run(
                        [
                            sys.executable,
                            "-I",
                            "-B",
                            ROOT / "packaging/ios_release.py",
                            "ipa",
                            path,
                        ],
                        env={
                            "PATH": os.defpath,
                            "TAG": "v1.0.0",
                            "BUILD": "1",
                            "IOS_BUNDLE_ID": "invalid.example.calendar",
                        },
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if failure:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(failure, result.stderr)
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)
