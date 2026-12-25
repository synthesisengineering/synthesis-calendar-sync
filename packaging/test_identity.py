"""Verify the marks distributed with the app before packaging."""
import json
import plistlib
import struct
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / "packaging" / "icons"


class Identity(unittest.TestCase):
    def test_apple_app(self):
        base = ROOT / "ios"
        icon = base / "Sources" / "App" / "AppIcon.icon"
        bundle = json.loads((icon / "icon.json").read_text())
        self.assertEqual({s.get("appearance") for s in bundle["fill-specializations"]}, {None, "dark"})
        images = [layer["image-name"] for group in bundle["groups"] for layer in group["layers"]]
        self.assertCountEqual(images, ["accent.svg", "paper.svg"])
        for image in images:
            self.assertIn("<svg", (icon / "Assets" / image).read_text())
        self.assertIn("AppIcon.icon in Resources", (base / "CalendarSync.xcodeproj/project.pbxproj").read_text())
        self.assertFalse((icon.parent / "Assets.xcassets/AppIcon.appiconset").exists())
        info = plistlib.loads((base / "Generated/Info.plist").read_bytes())
        self.assertEqual(info["CFBundleDisplayName"], "Synthesis Calendar")
        self.assertIn("CFBundleDisplayName: Synthesis Calendar", (base / "project.yml").read_text())

    def test_platform_icons(self):
        mac = (ASSETS / "CalendarSync.icns").read_bytes()
        self.assertEqual(struct.unpack(">4sI", mac[:8]), (b"icns", len(mac)))
        win = (ASSETS / "CalendarSync.ico").read_bytes()
        reserved, kind, count = struct.unpack("<HHH", win[:6])
        self.assertEqual((reserved, kind), (0, 1))
        self.assertTrue({16, 32, 48, 256} <= {win[6 + i * 16] or 256 for i in range(count)})
        png = (ROOT / "crates/desktop/assets/calendar-sync.png").read_bytes()
        self.assertEqual(struct.unpack(">II", png[16:24]), (256, 256))
        desktop = (ROOT / "packaging/calendar-sync.desktop").read_text()
        self.assertIn("Icon=org.synthesiswork.CalendarSync\n", desktop)
        self.assertIn("Name=Synthesis Calendar\n", desktop)


if __name__ == "__main__":
    unittest.main()
