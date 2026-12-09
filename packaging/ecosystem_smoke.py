"""Exercise the ecosystem's real per-user installer on a disposable native CI runner."""

import argparse
import contextlib
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import tempfile
import time
import tomllib
from pathlib import Path

import smoke


def windows_programs():
    path = smoke.command(
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "[Environment]::GetFolderPath('Programs')",
        capture_output=True,
        text=True,
    ).stdout.strip()
    return Path(path)


def windows_user_path():
    import winreg

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment") as key:
        try:
            value = winreg.QueryValueEx(key, "Path")[0]
        except FileNotFoundError:
            return ""
    return os.path.expandvars(value)


@contextlib.contextmanager
def windows_display(directory):
    # The hosted runner supplies a checked Mesa download for headless OpenGL.
    # Remove only the test's DLLs before the installer verifies its managed files.
    with contextlib.ExitStack() as cleanup:
        if driver := os.environ.get("CALENDAR_SMOKE_DISPLAY"):
            for source in Path(driver).glob("*.dll"):
                dest = directory / source.name
                if dest.exists():
                    raise ValueError(f"Test graphics driver conflicts with {dest.name}")
                shutil.copy2(source, dest)
                cleanup.callback(dest.unlink)
        yield


def windows_menu(shortcut, gui, data, screenshot):
    args = [
        "--data-dir",
        str(data),
        "--view",
        "calendar",
        "--smoke-test",
        "--screenshot",
        str(screenshot),
    ]
    command = """$ErrorActionPreference = 'Stop'
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($env:CALENDAR_TEST_SHORTCUT)
    if ($link.TargetPath -ne $env:CALENDAR_TEST_GUI) { throw 'Wrong Start menu executable' }
    Start-Process -FilePath $env:CALENDAR_TEST_SHORTCUT -ArgumentList $env:CALENDAR_TEST_ARGS -Wait
    """
    smoke.command(
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        command,
        env={
            **os.environ,
            "CALENDAR_TEST_SHORTCUT": str(shortcut),
            "CALENDAR_TEST_GUI": str(gui),
            "CALENDAR_TEST_ARGS": subprocess.list2cmdline(args),
        },
    )
    if (
        screenshot.read_bytes()[:8] != b"\x89PNG\r\n\x1a\n"
        or screenshot.stat().st_size < 2000
    ):
        raise ValueError("The real Start menu shortcut did not render the calendar")


def linux_menu(gui):
    # Activate the installed desktop ID the way a menu does. Match the launched
    # process to the managed executable and wait for its real X11 window.
    smoke.command("gtk-launch", "org.synthesiswork.CalendarSync")
    process = None
    try:
        for _ in range(100):
            if process is None:
                for exe in Path("/proc").glob("[0-9]*/exe"):
                    try:
                        if exe.readlink() == gui:
                            process = int(exe.parent.name)
                            break
                    except (PermissionError, FileNotFoundError):
                        continue
            if process is not None:
                windows = smoke.command(
                    "xwininfo", "-root", "-tree", capture_output=True, text=True
                ).stdout
                if '"Synthesis Calendar Sync"' in windows:
                    return
            time.sleep(0.1)
        raise ValueError("The installed desktop menu did not open its calendar window")
    finally:
        if (
            process is not None
            and Path(f"/proc/{process}/exe").resolve(strict=False) == gui
        ):
            os.kill(process, signal.SIGTERM)


def exercise(installer, files, target, screenshot, tmp):
    spec = importlib.util.spec_from_file_location("calendar_sync_install", installer)
    native = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(native)
    actual, suffix = native.target()
    if actual != target:
        raise ValueError(f"Runner selected {actual}, expected {target}")
    manifest_path = Path(__file__).resolve().parents[1] / "Cargo.toml"
    with manifest_path.open("rb") as source:
        product_version = tomllib.load(source)["workspace"]["package"]["version"]
    if native.VERSION != product_version:
        print(
            f"::notice::The ecosystem installer selects stable {native.VERSION}; {product_version} is an independent product version."
        )
        return
    stem = f"{native.CLI}-{native.VERSION}-{target}"
    manifest = smoke.one(files, f"*-{target}.sha256")
    if manifest.name != stem + ".sha256":
        raise ValueError(
            f"The ecosystem installer requires {stem}.sha256; packaging emitted {manifest.name}"
        )
    smoke.verify(files, target)
    # Replace the release origin only. The production code still selects its own
    # version, obtains its manifest, verifies the package, and runs the installer.
    feed = tmp / "release" / ("v" + native.VERSION)
    feed.mkdir(parents=True)
    asset = files / (stem + suffix)
    for source in (manifest, asset):
        shutil.copyfile(source, feed / source.name)
    native.BASE = feed.parent.as_uri()
    state = tmp / "ecosystem state"
    data = tmp / "invented calendar"
    os.environ["SYNTHESIS_HOME"] = str(state)
    windows = os.name == "nt"
    if windows:
        os.environ["LOCALAPPDATA"] = str(tmp / "Local AppData")
        shortcut = windows_programs() / "Synthesis Calendar Sync.lnk"
    else:
        os.environ["XDG_DATA_HOME"] = str(tmp / "Desktop data")
        os.environ["XDG_CONFIG_HOME"] = str(tmp / "Desktop config")
        shortcut = (
            Path(os.environ["XDG_DATA_HOME"])
            / "applications/org.synthesiswork.CalendarSync.desktop"
        )
    if shortcut.exists():
        raise ValueError("This test requires a clean user menu")
    receipt = state / "install/calendar-sync.json"
    if native.main([]) != 0:
        raise ValueError("The ecosystem install failed")
    try:
        first = receipt.read_bytes()
        saved = json.loads(first)
        if saved["phase"] != "ready" or saved["release_sha256"] != native.checksum(
            asset
        ):
            raise ValueError("The real package is missing from the installation record")
        feed.rename(tmp / "disconnected release")
        if native.main([]) != 0 or receipt.read_bytes() != first:
            raise ValueError(
                "Offline repeat installation did not reuse the verified files"
            )
        print(
            f"Installed verified {target} package and repeated installation with its release source offline.",
            flush=True,
        )
        base = Path(saved["base"])
        managed = base if windows else native.version_dir(base, native.VERSION, target)
        expected_cli, expected_gui = native.binaries(managed, target)
        search = windows_user_path() if windows else str(Path.home() / ".local/bin")
        cli = shutil.which(expected_cli.name, path=search)
        if not cli or Path(cli).resolve() != expected_cli or not shortcut.is_file():
            raise ValueError("The installed CLI or user menu shortcut does not resolve")
        display = windows_display(managed) if windows else contextlib.nullcontext()
        with display:
            if windows:
                windows_menu(
                    shortcut,
                    expected_gui,
                    data,
                    screenshot.with_name("ecosystem-start-menu.png"),
                )
            else:
                linux_menu(expected_gui)
            smoke.consumer(Path(cli).parent, data, screenshot)
        print(
            "Verified the user menu launch and the installed CLI with the invented family and focus schedule.",
            flush=True,
        )
    finally:
        if native.main(["--remove"]) != 0 or receipt.exists() or shortcut.exists():
            raise ValueError(
                "The ecosystem uninstaller left its receipt or user menu entry"
            )
    if windows and shutil.which(expected_cli.name, path=windows_user_path()):
        raise ValueError("The removed app still resolves through the user's PATH")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--installer", type=Path, required=True)
    parser.add_argument("--packages", type=Path, required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--screenshot", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        parser.error(
            "This test installs a real Start menu or desktop item and requires a disposable GitHub-hosted runner."
        )
    screenshot = args.screenshot.resolve()
    screenshot.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        dir=os.environ["RUNNER_TEMP"], prefix="calendar-ecosystem-"
    ) as directory:
        exercise(
            args.installer.resolve(),
            args.packages.resolve(),
            args.target,
            screenshot,
            Path(directory),
        )


if __name__ == "__main__":
    main()
