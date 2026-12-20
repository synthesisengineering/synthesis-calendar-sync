"""Offline acceptance checks for the Mac App Store packaging boundary."""

import datetime
import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import mac_store as store


class StorePackage(unittest.TestCase):
    def setUp(self):
        self.team = "TESTTEAM12"
        self.cert = b"example distribution signer"
        self.signer = hashlib.sha1(self.cert).hexdigest().upper()
        self.profile = {
            "TeamIdentifier": [self.team],
            "Platform": ["OSX"],
            "ExpirationDate": datetime.datetime(2080, 1, 1),
            "Entitlements": {
                store.APP_ID: self.team + "." + store.BUNDLE,
                store.TEAM_ID: self.team,
            },
            "DeveloperCertificates": [self.cert],
        }

    def rights(self):
        return store.rights_for(self.profile, self.team, self.signer)

    def test_store_entitlements_are_limited(self):
        rights = self.rights()
        self.assertEqual(
            set(rights),
            {
                store.SANDBOX,
                "com.apple.security.network.client",
                "com.apple.security.personal-information.calendars",
                store.APP_ID,
                store.TEAM_ID,
            },
        )
        self.assertEqual(
            store.CHILD_RIGHTS,
            {store.SANDBOX: True, "com.apple.security.inherit": True},
        )
        self.assertNotIn("NSContactsUsageDescription", store.metadata("1"))
        self.assertFalse(store.privacy()["NSPrivacyTracking"])
        self.assertEqual(store.privacy()["NSPrivacyCollectedDataTypes"], [])

    def test_reject_foreign_development_and_expired_profiles(self):
        for key, value in (
            ("Platform", ["iOS"]),
            ("TeamIdentifier", ["OTHERT1234"]),
            ("ProvisionsAllDevices", True),
            ("ProvisionedDevices", ["test"]),
            ("DeveloperCertificates", [b"other"]),
            ("ExpirationDate", datetime.datetime(1999, 1, 1)),
        ):
            with (
                self.subTest(key=key),
                patch.dict(self.profile, {key: value}),
                self.assertRaises(ValueError),
            ):
                self.rights()
        for key, value in (
            (store.APP_ID, self.team + ".example.other"),
            (store.TEAM_ID, "OTHERT1234"),
            ("get-task-allow", True),
            ("com.apple.security.get-task-allow", True),
        ):
            with (
                self.subTest(key=key),
                patch.dict(self.profile["Entitlements"], {key: value}),
                self.assertRaises(ValueError),
            ):
                self.rights()

    def test_no_developer_id_or_mixed_signing_roles(self):
        name = "3rd Party Mac Developer Application: Example (" + self.team + ")"
        with patch.object(
            store, "run", return_value=f' 1) {self.signer} "{name}"'.encode()
        ):
            self.assertEqual(
                store.identity(self.signer, "Application", self.team), name
            )
            with self.assertRaises(ValueError):
                store.identity(self.signer, "Installer", self.team)
        name = "Developer ID Application: Example (" + self.team + ")"
        with (
            patch.object(
                store, "run", return_value=f' 1) {self.signer} "{name}"'.encode()
            ),
            self.assertRaises(ValueError),
        ):
            store.identity(self.signer, "Application", self.team)

    def test_reject_changed_executables_extra_files_and_links(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / store.APP
            root.mkdir()
            file = root / "reader"
            file.write_bytes(b"invented")
            file.chmod(0o755)
            before = store.fingerprint(root)
            file.chmod(0o644)
            self.assertNotEqual(store.fingerprint(root), before)
            file.chmod(0o755)
            file.write_bytes(b"changed")
            self.assertNotEqual(store.fingerprint(root), before)
            file.write_bytes(b"invented")
            self.assertEqual(store.fingerprint(root), before)
            (root / "extra").write_bytes(b"extra")
            self.assertNotEqual(store.fingerprint(root), before)
            (root / "link").symlink_to(file)
            with self.assertRaises(ValueError):
                store.fingerprint(root)

    def test_listing_matches_the_package_and_manual_release(self):
        listing = json.loads((store.HERE / "mac_store_listing.json").read_text())
        metadata = store.metadata(listing["build"])
        self.assertEqual(listing["bundle_id"], metadata["CFBundleIdentifier"])
        self.assertEqual(listing["name"], metadata["CFBundleDisplayName"])
        self.assertEqual(listing["version"], metadata["CFBundleShortVersionString"])
        self.assertEqual(listing["release"], "MANUAL")
        self.assertEqual(listing["price"], "Free")
        self.assertEqual(
            listing["screenshots"], ["day.png", "week.png", "month.png", "agenda.png"]
        )
        for key, limit in {
            "name": 30,
            "subtitle": 30,
            "description": 4000,
            "keywords": 100,
            "review_notes": 4000,
        }.items():
            self.assertTrue(0 < len(listing[key].encode()) <= limit, key)

    def test_quarantine_is_checked_across_the_whole_bundle(self):
        root = Path("/tmp") / store.APP
        for item in (root, root / "Contents", root / "Contents/Resources/model"):
            with (
                self.subTest(item=item),
                patch.object(
                    store,
                    "run",
                    return_value=f"{item}: com.apple.quarantine\n".encode(),
                ) as xattr,
            ):
                with self.assertRaisesRegex(ValueError, "quarantine"):
                    store.check_attributes(root)
                xattr.assert_called_once_with("/usr/bin/xattr", "-rs", root)
        with patch.object(store, "run", return_value=b"app: com.apple.provenance\n"):
            store.check_attributes(root)
        with (
            patch.object(
                store, "run", side_effect=subprocess.CalledProcessError(1, "xattr")
            ),
            self.assertRaises(subprocess.CalledProcessError),
        ):
            store.check_attributes(root)

    @unittest.skipUnless(
        sys.platform == "darwin", "Requires native macOS file attributes"
    )
    def test_profile_bytes_only_and_rejected_attribute_after_copy(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            download = root / "download.provisionprofile"
            download.write_bytes(b"synthetic profile\x00\x01")
            mark = [
                "/usr/bin/xattr",
                "-w",
                "com.apple.quarantine",
                "0081;12345678;Test;",
            ]
            subprocess.run([*mark, download], check=True)
            app = root / store.APP
            contents = app / "Contents"
            contents.mkdir(parents=True)
            target = contents / "embedded.provisionprofile"
            store.embed_profile(download, target)
            self.assertEqual(target.read_bytes(), download.read_bytes())
            store.check_attributes(app)
            with self.assertRaisesRegex(ValueError, "quarantine"):
                store.check_attributes(download)
            with self.assertRaises(FileExistsError):
                store.embed_profile(download, target)
            subprocess.run([*mark, target], check=True)
            with self.assertRaisesRegex(ValueError, "quarantine"):
                store.check_attributes(app)

    def test_build_number_is_not_a_path(self):
        for number in ("0", "-1", "../1", "1.0", "", "0002"):
            with self.assertRaises(ValueError):
                store.metadata(number)
