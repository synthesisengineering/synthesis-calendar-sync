"""Verify checksums and exercise the CLI and rendered desktop from a package."""

import argparse
import hashlib
import json
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath

CLI = "synthesis-calendar-sync"
GUI = CLI + "-desktop"
TITLE = "Synthesis Calendar Sync"


def command(*args, **kwargs):
    return subprocess.run([str(a) for a in args], check=True, timeout=180, **kwargs)


def one(folder, pattern):
    files = list(folder.glob(pattern))
    if len(files) != 1:
        raise ValueError(f"Expected one {pattern} in {folder}, found {len(files)}")
    return files[0]


def verify(files, target):
    manifest = one(files, f"*-{target}.sha256")
    seen = set()
    for line in manifest.read_text().splitlines():
        wanted, name = line.split("  ", 1)
        if Path(name).name != name or name in seen:
            raise ValueError("Unexpected artifact name in the checksum list")
        seen.add(name)
        with (files / name).open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != wanted:
                raise ValueError(f"Checksum mismatch for {name}")
    if len(seen) != 2:
        raise ValueError("Expected the native installer and portable archive")


def consumer(bin_dir, data, screenshot):
    suffix = ".exe" if os.name == "nt" else ""
    cli, desktop = bin_dir / (CLI + suffix), bin_dir / (GUI + suffix)
    args = [cli, "--data-dir", data, "--json"]
    rows = json.loads(command(*args, "demo", capture_output=True).stdout)["rows"]
    if len(rows) < 4 or not {
        "Family commitment — please ask before booking",
        "Focus time — may book over",
        "Busy",
    } <= {r["title"] for r in rows}:
        raise ValueError("Packaged command did not project the sample schedule")
    status = json.loads(command(*args, "status", capture_output=True).stdout)
    if status["accounts"] or status["routes"]:
        raise ValueError("Expected a new, unconnected data directory")
    agenda = json.loads(
        command(
            *args,
            "agenda",
            "--sample",
            "--from",
            "2027-03-15",
            "--days",
            "7",
            capture_output=True,
        ).stdout
    )
    if not agenda["items"] or not any(event["copies"] for event in agenda["items"]):
        raise ValueError(
            "Expected originals and linked destination copies from the packaged owner calendar"
        )
    for view, path in [
        ("calendar", screenshot),
        ("assistant", screenshot.with_name(screenshot.stem + "-assistant.png")),
    ]:
        command(
            desktop,
            "--data-dir",
            data,
            "--view",
            view,
            "--smoke-test",
            "--screenshot",
            path,
        )
        contents = path.read_bytes()
        if contents[:8] != b"\x89PNG\r\n\x1a\n" or len(contents) < 2000:
            raise ValueError(f"Packaged desktop did not render its {view}")
        width, height = struct.unpack(">II", contents[16:24])
        if min(width, height) < 300:
            raise ValueError("Unexpected native window size")
        print(f"Packaged CLI and {width}x{height} native {view} verified.")


def mac(files, tmp, args):
    target = args.target
    pkg, archive = one(files, f"*-{target}.pkg"), one(files, f"*-{target}.zip")
    expanded = tmp / "expanded"
    command("pkgutil", "--expand-full", pkg, expanded)
    expanded_app = one(expanded, "**/Applications/*.app")
    command("codesign", "--verify", "--strict", "--deep", expanded_app)
    link = one(expanded, f"**/usr/local/bin/{CLI}")
    if not link.is_symlink() or not str(link.readlink()).endswith(
        f"{TITLE}.app/Contents/MacOS/{CLI}"
    ):
        raise ValueError("Package CLI link does not point to its bundled command")
    portable = tmp / "portable"
    command("ditto", "-x", "-k", archive, portable)
    command("codesign", "--verify", "--deep", "--strict", portable / (TITLE + ".app"))
    if args.install:
        command("sudo", "installer", "-pkg", pkg, "-target", "/")
        live = Path("/Applications") / (TITLE + ".app") / "Contents/MacOS"
        linked = Path("/usr/local/bin") / CLI
        if linked.resolve() != (live / CLI).resolve():
            raise ValueError("System installer left an invalid command-line link")
        consumer(live, tmp / "data", args.screenshot)
    else:
        consumer(expanded_app / "Contents/MacOS", tmp / "data", args.screenshot)


def windows(files, tmp, args):
    archive = one(files, f"*-{args.target}.zip")
    dest = tmp / "portable"
    with zipfile.ZipFile(archive) as package:
        package.extractall(dest)
    if args.install:
        setup = one(files, f"*-{args.target}-setup.exe")
        dest = tmp / "installed"
        command(setup, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", f"/DIR={dest}")
    # Headless Windows runners supply an integrity-checked OpenGL driver
    # beside the installed executable. This only changes the disposable test.
    if driver := os.environ.get("CALENDAR_SMOKE_DISPLAY"):
        for library in Path(driver).glob("*.dll"):
            shutil.copy2(library, dest)
    try:
        consumer(dest, tmp / "data", args.screenshot)
    finally:
        if args.install:
            command(
                dest / "unins000.exe", "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"
            )
            if (dest / (CLI + ".exe")).exists() or (dest / (GUI + ".exe")).exists():
                raise ValueError("Uninstaller left an application executable")


def linux(files, tmp, args):
    deb, portable = (
        one(files, f"*-{args.target}.deb"),
        one(files, f"*-{args.target}.tar.gz"),
    )
    debroot = tmp / "deb"
    command("dpkg-deb", "-x", deb, debroot)
    for name in [CLI, GUI]:
        if not os.access(debroot / "usr/bin" / name, os.X_OK):
            raise ValueError(f"Debian package is missing {name}")
    if args.install:
        command("sudo", "apt-get", "install", "-y", "--no-install-recommends", deb)
        consumer(Path("/usr/bin"), tmp / "debian-data", args.screenshot)
        command("sudo", "dpkg", "--remove", CLI)
    with tarfile.open(portable) as archive:
        for member in archive:
            relative = PurePosixPath(member.name)
            if relative.is_absolute() or ".." in relative.parts or "\\" in member.name:
                raise ValueError("Unexpected path in the Linux package")
            target = (tmp / "portable").joinpath(*relative.parts)
            if member.isdir():
                target.mkdir(parents=True, exist_ok=True)
            elif member.isfile():
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(member) as source, target.open("xb") as dest:
                    shutil.copyfileobj(source, dest)
                target.chmod(member.mode & 0o777)
            else:
                raise ValueError("Unexpected link or special file in the Linux package")
    payload = one(tmp / "portable", "*")
    home = tmp / "user home"
    home.mkdir()
    env = {**os.environ, "HOME": str(home), "XDG_DATA_HOME": str(home / "My Data")}
    command("sh", payload / "install.sh", env=env)
    consumer(home / ".local/bin", tmp / "portable-data", args.screenshot)
    command("sh", home / "My Data" / CLI / "uninstall.sh", env=env)
    if (home / ".local/bin" / CLI).is_symlink() or (
        home / ".local/bin" / GUI
    ).is_symlink():
        raise ValueError("The user-local uninstall left a command link")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packages", type=Path, required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--screenshot", type=Path, required=True)
    parser.add_argument(
        "--install",
        action="store_true",
        help="Exercise the system installer on a disposable runner",
    )
    args = parser.parse_args()
    args.screenshot = args.screenshot.resolve()
    args.screenshot.parent.mkdir(parents=True, exist_ok=True)
    files = args.packages.resolve()
    verify(files, args.target)
    with tempfile.TemporaryDirectory(prefix="calendar-smoke-") as folder:
        tmp = Path(folder)
        if sys.platform == "darwin":
            mac(files, tmp, args)
        elif os.name == "nt":
            windows(files, tmp, args)
        else:
            linux(files, tmp, args)


if __name__ == "__main__":
    main()
