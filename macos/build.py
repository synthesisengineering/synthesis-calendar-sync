"""Build a separate macOS pilot app. Does not authorize a route, access calendars or install at login."""

import argparse
import plistlib
import shutil
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def build(directory: Path, icon: Path):
    if not icon.is_file() or icon.read_bytes()[:4] != b"icns":
        raise ValueError("Pass the packaged desktop app's CalendarSync.icns")
    app = directory / "Synthesis Calendar Sync — Personal.app"
    app.mkdir(mode=0o700, parents=True, exist_ok=False)
    mac, resources = app / "Contents/MacOS", app / "Contents/Resources"
    mac.mkdir(parents=True)
    resources.mkdir()
    subprocess.run(
        [
            "/usr/bin/swiftc",
            "-parse-as-library",
            "-warnings-as-errors",
            "-O",
            ROOT / "Plan.swift",
            ROOT / "CalendarStore.swift",
            ROOT / "Agent.swift",
            "-o",
            mac / "CalendarSyncPersonal",
        ],
        check=True,
    )
    shutil.copyfile(ROOT / "google_source.py", resources / "google_source.py")
    shutil.copyfile(icon, resources / "CalendarSync.icns")
    info = {
        "CFBundleIdentifier": "org.Synthesis-Work.Calendar-Sync.Personal",
        "CFBundleName": "Calendar Sync Personal",
        "CFBundleDisplayName": "Synthesis Calendar Sync — Personal",
        "CFBundleShortVersionString": "0.1.0",
        "CFBundleVersion": "1",
        "CFBundleExecutable": "CalendarSyncPersonal",
        "CFBundleIconFile": "CalendarSync",
        "CFBundlePackageType": "APPL",
        "LSUIElement": True,
        "LSMinimumSystemVersion": "14.0",
        "NSCalendarsFullAccessUsageDescription": "Check the selected iCloud calendar and maintain only Busy blocks for the approved one-way personal route. Calendar Sync never edits an original.",
    }
    (app / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
    subprocess.run(
        ["/usr/bin/codesign", "--sign", "-", "--timestamp=none", app], check=True
    )
    subprocess.run(
        ["/usr/bin/codesign", "--verify", "--deep", "--strict", app], check=True
    )


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--icon", required=True, type=Path)
    options = cli.parse_args()
    build(options.directory, options.icon)
