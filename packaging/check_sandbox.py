"""Run Calendar's sample-only checks on macOS with no sandbox exceptions.

This checks helper and optional desktop containment. It cannot certify a release, sign for
distribution, or exercise consented access to live calendars or contacts.
"""

import argparse
import platform
import plistlib
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path

import prepare_model

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
BUNDLE = "org.synthesiswork.CalendarSandboxCheck"


def run(*args):
    subprocess.run(args, check=True, timeout=180, cwd=ROOT)


def check(stage, screenshots=None):
    app = stage / "CalendarSandboxCheck.app"
    tools = app / "Contents" / "MacOS"
    tools.mkdir(parents=True)
    host = tools / "CalendarSandboxCheck"
    cli = tools / "synthesis-calendar-sync"
    shutil.copyfile(ROOT / "target" / "release" / cli.name, cli)
    cli.chmod(0o755)
    info = {
        "CFBundleIdentifier": BUNDLE,
        "CFBundleExecutable": host.name,
        "CFBundleName": host.name,
        "CFBundlePackageType": "APPL",
        "CFBundleShortVersionString": "1.0",
        "CFBundleVersion": "1",
        "LSBackgroundOnly": True,
    }
    (tools.parent / "Info.plist").write_bytes(plistlib.dumps(info))
    rights = {"com.apple.security.app-sandbox": True}
    main, child = stage / "host.plist", stage / "helper.plist"
    main.write_bytes(plistlib.dumps(rights))
    child.write_bytes(plistlib.dumps({**rights, "com.apple.security.inherit": True}))
    swift = [
        "xcrun",
        "swiftc",
        "-parse-as-library",
        "-module-cache-path",
        stage / "modules",
    ]
    index = ROOT / "ios" / "Sources" / "CalendarIndex"
    reader, model = tools / "MacCalendarReader", tools / "CalendarLanguageModel"
    run(
        *swift,
        index / "CalendarIndex.swift",
        index / "Agenda.swift",
        HERE / "LocalBlockLinks.swift",
        HERE / "MacCalendarReader.swift",
        "-o",
        reader,
    )
    run(
        *swift,
        index / "TitleSuggestions.swift",
        HERE / "CalendarLanguageModel.swift",
        "-o",
        model,
    )
    run(*swift, HERE / "CalendarSandboxCheck.swift", "-o", host)
    sign = ["codesign", "-f", "-s", "-", "--timestamp=none", "--options", "runtime"]
    for binary in (reader, model, cli):
        run(*sign, "-i", BUNDLE + "." + binary.name, "--entitlements", child, binary)
    run(*sign, "--entitlements", main, app)
    run("codesign", "--verify", "--deep", "--strict", app)
    run(host)
    if screenshots is not None:
        check_desktop(stage, screenshots, (reader, model, cli), main, child, sign)


def check_desktop(stage, screenshots, helpers, main, child, sign):
    """Run the shipping UI in its own temporary application, with no live profile."""
    app = stage / "Synthesis Calendar.app"
    bundle = "org.synthesiswork.CalendarSandboxPreview"
    contents = app / "Contents"
    tools = contents / "MacOS"
    resources = contents / "Resources"
    tools.mkdir(parents=True)
    resources.mkdir()
    source = ROOT / "target" / "release"
    desktop = tools / "synthesis-calendar-sync-desktop"
    shutil.copyfile(source / desktop.name, desktop)
    desktop.chmod(0o755)
    prepare_model.include(source, resources)
    (contents / "Info.plist").write_bytes(
        plistlib.dumps(
            {
                "CFBundleIdentifier": bundle,
                "CFBundleExecutable": desktop.name,
                "CFBundleName": "Synthesis Calendar",
                "CFBundlePackageType": "APPL",
                "CFBundleShortVersionString": "1.0",
                "CFBundleVersion": "1",
                "NSHighResolutionCapable": True,
                "NSPrincipalClass": "NSApplication",
            }
        )
    )
    for helper in helpers:
        target = tools / helper.name
        shutil.copyfile(helper, target)
        target.chmod(0o755)
        run(*sign, "-i", bundle + "." + target.name, "--entitlements", child, target)
    run(*sign, "--entitlements", main, app)
    run("codesign", "--verify", "--deep", "--strict", app)
    for binary in (desktop, *(tools / h.name for h in helpers)):
        actual = subprocess.check_output(
            # Modern codesign defaults to a human-readable dictionary.
            ["codesign", "--display", "--entitlements", "-", "--xml", binary],
            timeout=30,
        )
        expected = main if binary == desktop else child
        if plistlib.loads(actual) != plistlib.loads(expected.read_bytes()):
            raise ValueError("Unexpected signed sandbox permissions")

    capture_desktop(desktop, stage, screenshots)


def capture_desktop(desktop, stage, screenshots):
    """Capture the actual native UI in a disposable profile."""
    captures = {}
    for layout in ("day", "week", "month", "agenda"):
        png = subprocess.check_output(
            [desktop, "--capture-sample", layout],
            cwd=stage,
            stdin=subprocess.DEVNULL,
            timeout=160,
        )
        if (
            not png.startswith(b"\x89PNG\r\n\x1a\n")
            or png[24:26] != bytes((8, 2))
            or len(png) < 8000
            or not png.endswith(b"IEND\xaeB`\x82")
        ):
            raise ValueError(f"Incomplete or non-RGB {layout} capture")
        size = struct.unpack(">II", png[16:24])
        if size not in {(1280, 800), (1440, 900), (2560, 1600), (2880, 1800)}:
            raise ValueError(f"Unsupported Mac screenshot size: {size}")
        if png in captures.values():
            raise ValueError(f"Repeated layout for {layout}")
        captures[layout] = png
        print("Sandboxed", layout, *size, "RGB")
    screenshots.mkdir(parents=True, mode=0o700)
    for name, png in captures.items():
        with (screenshots / (name + ".png")).open("xb") as image:
            image.write(png)


if __name__ == "__main__":
    if platform.system() != "Darwin":
        raise SystemExit("This check needs macOS App Sandbox")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="Also run the sandboxed desktop and write invented calendars to a new folder.",
    )
    opts = parser.parse_args()
    if opts.screenshots and (
        opts.screenshots.exists() or opts.screenshots.is_symlink()
    ):
        parser.error("Choose a new screenshot folder.")
    with tempfile.TemporaryDirectory(prefix="calendar-sandbox-") as directory:
        check(Path(directory).resolve(), opts.screenshots)
