"""Package already-built native binaries on their target operating system."""

import argparse
import hashlib
import os
import platform
import plistlib
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile
import zlib
from pathlib import Path

import prepare_model

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
TITLE = "Synthesis Calendar"
APP_ID = "org.synthesiswork.CalendarSync"
CLI = "synthesis-calendar-sync"
GUI = CLI + "-desktop"


def run(*args, **kwargs):
    return subprocess.run([str(v) for v in args], check=True, **kwargs)


def icon(size):
    """The product mark, a pair of offset calendar blocks on a dark green tile."""
    raw = bytearray()
    for y in range(size):
        raw.append(0)
        for x in range(size):
            px, py = (x + 0.5) / size, (y + 0.5) / size
            corner_x = max(0.13 - px, px - 0.87, 0)
            corner_y = max(0.13 - py, py - 0.87, 0)
            color = (26, 68, 55, 255)
            if corner_x * corner_x + corner_y * corner_y >= 0.13**2:
                color = (0, 0, 0, 0)
            elif 0.19 < px < 0.70 and 0.22 < py < 0.7:
                color = (164, 206, 180, 255)
            if 0.30 < px < 0.81 and 0.33 < py < 0.81:
                color = (247, 249, 239, 255)
                if 0.35 < px < 0.76 and (0.38 < py < 0.46 or 0.52 < py < 0.76):
                    color = (31, 81, 64, 255)
                if 0.54 < px < 0.72 and 0.6 < py < 0.71:
                    color = (164, 206, 180, 255)
            raw.extend(color)

    def chunk(tag, data):
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    header = struct.pack(">2I5B", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw))
        + chunk(b"IEND", b"")
    )


def include_binaries(source, dest, suffix=""):
    dest.mkdir(parents=True, exist_ok=True)
    for name in (CLI, GUI):
        target = dest / (name + suffix)
        shutil.copy2(source / (name + suffix), target)
        target.chmod(0o755)


def compile_mac_helpers(invoke, swift, reader, language, *, store=False):
    """Use the same Swift inputs for direct, Store and sandbox builds."""
    index = ROOT / "ios/Sources/CalendarIndex"
    # CalendarEntry validates titles with the same rules as the model helper.
    suggestions = index / "TitleSuggestions.swift"
    editor = ("-DCALENDAR_STORE", HERE / "StoreEvents.swift") if store else ()
    invoke(
        *swift,
        *editor,
        index / "CalendarIndex.swift",
        index / "Agenda.swift",
        suggestions,
        HERE / "LocalBlockLinks.swift",
        HERE / "MacCalendarReader.swift",
        "-o",
        reader,
    )
    invoke(*swift, suggestions, HERE / "CalendarLanguageModel.swift", "-o", language)


def macos(binary, out, staging, version, stem):
    root = staging / "root"
    app = root / "Applications" / (TITLE + ".app")
    contents = app / "Contents"
    mac = contents / "MacOS"
    resources = contents / "Resources"
    resources.mkdir(parents=True)
    shutil.copyfile(ROOT / "macos/owner_events.py", resources / "owner_events.py")
    include_binaries(binary, mac)
    prepare_model.include(binary, resources)
    reader = mac / "MacCalendarReader"
    language = mac / "CalendarLanguageModel"
    arch = "arm64" if stem.endswith("aarch64-apple-darwin") else "x86_64"
    swift = [
        "xcrun",
        "swiftc",
        "-O",
        "-parse-as-library",
        "-target",
        arch + "-apple-macosx13.0",
    ]
    compile_mac_helpers(run, swift, reader, language)
    run(reader, "self-check")
    run(language, "self-check")
    shutil.copy2(ROOT / "LICENSE", resources)
    with (contents / "Info.plist").open("wb") as dest:
        plistlib.dump(
            {
                "CFBundleDisplayName": TITLE,
                "CFBundleName": TITLE,
                "CFBundleIdentifier": APP_ID,
                "CFBundleExecutable": GUI,
                "CFBundlePackageType": "APPL",
                "CFBundleIconFile": "CalendarSync.icns",
                "CFBundleInfoDictionaryVersion": "6.0",
                "CFBundleShortVersionString": version.split("-")[0],
                "CFBundleVersion": version.split("-")[0],
                "LSMinimumSystemVersion": "13.0",
                "NSHighResolutionCapable": True,
                "NSPrincipalClass": "NSApplication",
                "NSContactsUsageDescription": "Search names and email addresses in your Mac contacts to suggest guests. You choose whom to invite.",
                "NSCalendarsFullAccessUsageDescription": "Compare busy times and view events on calendars you select. This device reader never changes calendar events.",
                "NSCalendarsUsageDescription": "Read selected calendars to compare availability on this Mac.",
            },
            dest,
        )
    iconset = staging / "CalendarSync.iconset"
    iconset.mkdir()
    for size in [16, 32, 128, 256, 512]:
        (iconset / f"icon_{size}x{size}.png").write_bytes(icon(size))
        (iconset / f"icon_{size}x{size}@2x.png").write_bytes(icon(size * 2))
    run("iconutil", "-c", "icns", "-o", resources / "CalendarSync.icns", iconset)
    identity = os.environ.get("CALENDAR_MAC_APP_IDENTITY", "-")
    sign = ["codesign", "--force", "--sign", identity]
    if identity != "-":
        sign.extend(["--timestamp", "--options", "runtime"])
    for path in [reader, language, mac / CLI, mac / GUI, app]:
        run(*sign, path)
    run("codesign", "--verify", "--deep", "--strict", app)
    link = root / "usr/local/bin" / CLI
    link.parent.mkdir(parents=True)
    link.symlink_to("/Applications/" + TITLE + ".app/Contents/MacOS/" + CLI)
    pkg = out / (stem + ".pkg")
    flags = []
    if installer := os.environ.get("CALENDAR_MAC_INSTALLER_IDENTITY"):
        flags = ["--sign", installer, "--timestamp"]
    # The public CLI symlink requires one predictable destination on upgrade.
    components = staging / "components.plist"
    run("pkgbuild", "--analyze", "--root", root, components)
    with components.open("rb") as src:
        bundles = plistlib.load(src)
    for item in bundles:
        item["BundleIsRelocatable"] = False
    with components.open("wb") as dst:
        plistlib.dump(bundles, dst)
    run(
        "pkgbuild",
        "--root",
        root,
        "--component-plist",
        components,
        "--install-location",
        "/",
        "--identifier",
        APP_ID,
        "--version",
        version,
        *flags,
        pkg,
    )
    if profile := os.environ.get("CALENDAR_MAC_NOTARY_PROFILE"):
        run(
            "xcrun",
            "notarytool",
            "submit",
            pkg,
            "--keychain-profile",
            profile,
            "--wait",
        )
        run("xcrun", "stapler", "staple", pkg)
        run("xcrun", "stapler", "validate", pkg)
        run("pkgutil", "--check-signature", pkg)
    # A user may drag the signed app into ~/Applications without admin access.
    zip_path = out / (stem + ".zip")
    run("ditto", "-c", "-k", "--keepParent", app, zip_path)
    if profile := os.environ.get("CALENDAR_MAC_NOTARY_PROFILE"):
        run(
            "xcrun",
            "notarytool",
            "submit",
            zip_path,
            "--keychain-profile",
            profile,
            "--wait",
        )
        run("xcrun", "stapler", "staple", app)
        run("xcrun", "stapler", "validate", app)
        zip_path.unlink()
        run("ditto", "-c", "-k", "--keepParent", app, zip_path)
    return [pkg, zip_path]


def windows(binary, out, staging, version, stem):
    bundled = staging / "binaries"
    include_binaries(binary, bundled, ".exe")
    prepare_model.include(binary, bundled)
    signer = os.environ.get("CALENDAR_WINDOWS_CERTIFICATE_SHA1")
    dlib = os.environ.get("CALENDAR_WINDOWS_SIGNING_DLIB")
    metadata = os.environ.get("CALENDAR_WINDOWS_SIGNING_METADATA")
    flags = []
    if dlib or metadata:
        if not (dlib and metadata):
            raise ValueError(
                "Artifact Signing requires its client and account metadata"
            )
        flags = [
            "/dlib",
            dlib,
            "/dmdf",
            metadata,
            "/tr",
            "http://timestamp.acs.microsoft.com",
        ]
    elif signer:
        flags = ["/sha1", signer, "/tr", "http://timestamp.digicert.com"]
    if flags:
        for name in [CLI, GUI]:
            run(
                "signtool",
                "sign",
                "/fd",
                "SHA256",
                "/td",
                "SHA256",
                *flags,
                bundled / (name + ".exe"),
            )
    portable = out / (stem + ".zip")
    with zipfile.ZipFile(portable, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for name in [CLI, GUI]:
            archive.write(bundled / (name + ".exe"), name + ".exe")
        archive.write(ROOT / "LICENSE", "LICENSE.txt")
        model = bundled / prepare_model.FOLDER
        if model.is_dir():
            for resource in sorted(model.iterdir()):
                archive.write(resource, resource.relative_to(bundled))
    program = (
        shutil.which("ISCC.exe")
        or Path(os.environ.get("ProgramFiles(x86)", "")) / "Inno Setup 6/ISCC.exe"
    )
    png = icon(256)
    ico = staging / "calendar.ico"
    ico.write_bytes(
        struct.pack("<HHH", 0, 1, 1)
        + struct.pack("<BBBBHHII", 0, 0, 0, 0, 1, 32, len(png), 22)
        + png
    )
    run(
        program,
        "/Qp",
        f"/DProductVersion={version}",
        f"/DBin={bundled}",
        f"/DOut={out}",
        f"/DStem={stem}",
        f"/DLicenseFile={ROOT / 'LICENSE'}",
        f"/DIconFile={ico}",
        HERE / "windows.iss",
    )
    setup = out / (stem + "-setup.exe")
    if flags:
        run("signtool", "sign", "/fd", "SHA256", "/td", "SHA256", *flags, setup)
        for executable in [setup, bundled / (CLI + ".exe"), bundled / (GUI + ".exe")]:
            run("signtool", "verify", "/pa", executable)
    return [setup, portable]


def linux(binary, out, staging, version, stem, target):
    payload = staging / stem
    include_binaries(binary, payload / "bin")
    prepare_model.include(binary, payload / "bin")
    (payload / "calendar-sync.png").write_bytes(icon(256))
    for file in ["calendar-sync.desktop", "install.sh", "uninstall.sh"]:
        shutil.copy2(HERE / file, payload / file)
    for file in ("install.sh", "uninstall.sh"):
        (payload / file).chmod(0o755)
    shutil.copy2(ROOT / "LICENSE", payload / "LICENSE")
    tar_path = out / (stem + ".tar.gz")
    with tarfile.open(tar_path, "w:gz") as archive:
        archive.add(payload, arcname=stem)
    root = staging / "debian"
    include_binaries(binary, root / "usr/bin")
    (root / "usr/share/synthesis-calendar-sync").mkdir(parents=True, exist_ok=True)
    prepare_model.include(binary, root / "usr/share/synthesis-calendar-sync")
    for source, relative in [
        (
            payload / "calendar-sync.png",
            f"usr/share/icons/hicolor/256x256/apps/{APP_ID}.png",
        ),
        (payload / "calendar-sync.desktop", f"usr/share/applications/{APP_ID}.desktop"),
        (payload / "LICENSE", f"usr/share/doc/{CLI}/copyright"),
    ]:
        dest = root / relative
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, dest)
    arch = {"x86_64-unknown-linux-gnu": "amd64", "aarch64-unknown-linux-gnu": "arm64"}[
        target
    ]
    versions = set()
    for name in [CLI, GUI]:
        info = run(
            "readelf", "--version-info", binary / name, capture_output=True, text=True
        ).stdout
        versions.update(re.findall(r"\bGLIBC_(\d+(?:\.\d+)+)\b", info))
    if not versions:
        raise RuntimeError("Could not determine this build's required glibc version")
    glibc = max(versions, key=lambda v: tuple(int(p) for p in v.split(".")))
    (root / "DEBIAN").mkdir()
    (root / "DEBIAN/control").write_text(
        f"Package: {CLI}\nVersion: {version}\nArchitecture: {arch}\n"
        "Maintainer: Synthesis Engineering <synthesisengineering@users.noreply.github.com>\nSection: utils\nPriority: optional\n"
        f"Depends: libc6 (>= {glibc}), libgcc-s1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxkbcommon0, libxkbcommon-x11-0, libgl1, libegl1, libwayland-client0, libwayland-egl1, libdbus-1-3\n"
        "Recommends: gnome-keyring | keepassxc, libgl1-mesa-dri\n"
        "Homepage: https://synthesiswork.org/calendar-sync/\nDescription: Local-first cross-calendar availability\n"
        " Includes the native desktop app and command-line client.\n"
    )
    deb = out / (stem + ".deb")
    run("dpkg-deb", "--root-owner-group", "--build", root, deb)
    return [deb, tar_path]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"][
        "version"
    ]
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[\w.-]+)?", version):
        raise SystemExit("Unexpected workspace version")
    targets = {
        "Darwin": {"aarch64-apple-darwin", "x86_64-apple-darwin"},
        "Windows": {"x86_64-pc-windows-msvc"},
        "Linux": {"aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"},
    }
    system = platform.system()
    if args.target not in targets.get(system, {}):
        raise SystemExit("Run the packaging step on the target operating system")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    stem = f"{CLI}-{version}-{args.target}"
    with tempfile.TemporaryDirectory(prefix="calendar-package-") as tmp:
        inputs = (args.bin_dir.resolve(), out, Path(tmp), version, stem)
        if system == "Linux":
            packages = linux(*inputs, args.target)
        elif system == "Darwin":
            packages = macos(*inputs)
        else:
            packages = windows(*inputs)
    checksums = []
    for package in sorted(packages):
        with package.open("rb") as file:
            sha = hashlib.file_digest(file, "sha256").hexdigest()
        checksums.append(f"{sha}  {package.name}")
        print(package.name)
    (out / (stem + ".sha256")).write_text(
        "\n".join(checksums) + "\n", encoding="utf-8", newline="\n"
    )


if __name__ == "__main__":
    main()
