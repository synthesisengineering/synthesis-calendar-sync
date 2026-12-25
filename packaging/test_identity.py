"""Verify the marks distributed with the app before packaging."""

import json
import plistlib
import struct
import unittest
from io import BytesIO
from pathlib import Path
from zipfile import ZipFile

import ios_release

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / "packaging" / "icons"


class Identity(unittest.TestCase):
    def test_apple_app(self):
        base = ROOT / "ios"
        icon = base / "Sources" / "App" / "AppIcon.icon"
        bundle = json.loads((icon / "icon.json").read_text())
        self.assertEqual(
            {s.get("appearance") for s in bundle["fill-specializations"]},
            {None, "dark"},
        )
        images = [
            layer["image-name"]
            for group in bundle["groups"]
            for layer in group["layers"]
        ]
        self.assertCountEqual(images, ["accent.svg", "paper.svg"])
        for image in images:
            self.assertIn("<svg", (icon / "Assets" / image).read_text())
        self.assertIn(
            "AppIcon.icon in Resources",
            (base / "CalendarSync.xcodeproj/project.pbxproj").read_text(),
        )
        self.assertFalse((icon.parent / "Assets.xcassets/AppIcon.appiconset").exists())
        info = plistlib.loads((base / "Generated/Info.plist").read_bytes())
        self.assertEqual(info["CFBundleDisplayName"], "Synthesis Calendar")
        self.assertIn(
            "CFBundleDisplayName: Synthesis Calendar",
            (base / "project.yml").read_text(),
        )

    def test_platform_icons(self):
        mac = (ASSETS / "CalendarSync.icns").read_bytes()
        self.assertEqual(struct.unpack(">4sI", mac[:8]), (b"icns", len(mac)))
        win = (ASSETS / "CalendarSync.ico").read_bytes()
        reserved, kind, count = struct.unpack("<HHH", win[:6])
        self.assertEqual((reserved, kind), (0, 1))
        self.assertTrue(
            {16, 32, 48, 256} <= {win[6 + i * 16] or 256 for i in range(count)}
        )
        png = (ROOT / "crates/desktop/assets/calendar-sync.png").read_bytes()
        self.assertEqual(struct.unpack(">II", png[16:24]), (256, 256))
        desktop = (ROOT / "packaging/calendar-sync.desktop").read_text()
        self.assertIn("Icon=org.synthesiswork.CalendarSync\n", desktop)
        self.assertIn("Name=Synthesis Calendar\n", desktop)


class PackagedIdentity(unittest.TestCase):
    def setUp(self):
        self.info = {"CFBundleDisplayName": "Synthesis Calendar"}
        for suffix, name in [("", "AppIcon60x60"), ("~ipad", "AppIcon76x76")]:
            self.info["CFBundleIcons" + suffix] = {
                "CFBundlePrimaryIcon": {
                    "CFBundleIconName": "AppIcon",
                    "CFBundleIconFiles": [name],
                }
            }
        self.files = {
            "Assets.car": b"fixture",
            "AppIcon60x60@2x.png": b"fixture",
            "AppIcon76x76@2x~ipad.png": b"fixture",
        }

    def check(self, base):
        buffer = BytesIO()
        with ZipFile(buffer, "w") as archive:
            for name, data in self.files.items():
                archive.writestr(base + name, data)
        with ZipFile(buffer) as archive:
            ios_release.check_app_icon(archive, base, self.info)

    def test_compiled_phone_and_tablet_art(self):
        for base in ("CalendarSync.app/", "Payload/CalendarSync.app/"):
            self.check(base)

    def test_copying_icon_source_is_not_a_compiled_icon(self):
        self.files = {"AppIcon.icon/icon.json": b"{}"}
        with self.assertRaisesRegex(ValueError, "Assets.car"):
            self.check("CalendarSync.app/")

    def test_missing_tablet_icon_fails(self):
        del self.files["AppIcon76x76@2x~ipad.png"]
        with self.assertRaisesRegex(ValueError, "AppIcon76x76"):
            self.check("Payload/CalendarSync.app/")

    def test_unregistered_icon_fails(self):
        del self.info["CFBundleIcons"]
        with self.assertRaisesRegex(ValueError, "CFBundleIcons"):
            self.check("CalendarSync.app/")

    def test_empty_catalog_fails(self):
        self.files["Assets.car"] = b""
        with self.assertRaisesRegex(ValueError, "Assets.car"):
            self.check("CalendarSync.app/")


if __name__ == "__main__":
    unittest.main()
