"""Verify checksums and exercise the CLI and rendered desktop from a package."""

import argparse
import hashlib
import importlib.util
import json
import os
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from pathlib import Path, PurePosixPath

CLI = "synthesis-calendar-sync"
GUI = CLI + "-desktop"
TITLE = "Synthesis Calendar"


def command(*args, **kwargs):
    return subprocess.run([str(a) for a in args], check=True, timeout=180, **kwargs)


def one(folder, pattern):
    files = list(folder.glob(pattern))
    if len(files) != 1:
        raise ValueError(f"Expected one {pattern} in {folder}, found {len(files)}")
    return files[0]


def verify(files, target):
    manifest = one(files, f"*-{target}.sha256")
    data = manifest.read_bytes()
    if b"\r" in data or not data.endswith(b"\n"):
        raise ValueError("Release checksum manifests must use portable LF line endings")
    seen = set()
    for line in data.decode("utf-8").splitlines():
        wanted, name = line.split("  ", 1)
        if Path(name).name != name or name in seen:
            raise ValueError("Unexpected artifact name in the checksum list")
        seen.add(name)
        with (files / name).open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != wanted:
                raise ValueError(f"Checksum mismatch for {name}")
    if len(seen) != 2:
        raise ValueError("Expected the native installer and portable archive")


def windows_sync_pass(data_tail):
    query = r"""$ErrorActionPreference='Stop'
$name='Synthesis Calendar Sync'
$task=Get-ScheduledTask -TaskName $name -TaskPath '\'
$info=Get-ScheduledTaskInfo -TaskName $name -TaskPath '\'
$doc=[xml](Export-ScheduledTask -TaskName $name -TaskPath '\')
$now=Get-Date
[pscustomobject]@{
 interval=[string]$doc.Task.Triggers.CalendarTrigger.Repetition.Interval
 logon=[bool]$doc.Task.Triggers.LogonTrigger.UserId
 arguments=[string]$doc.Task.Actions.Exec.Arguments
 result=[long]$info.LastTaskResult
 subsequent=$info.NextRunTime.ToString('o')
 completed=($info.LastTaskResult -eq 0 -and $info.LastRunTime -ge $now.AddMinutes(-2) -and $task.State -eq 'Ready')
 next=($info.NextRunTime -gt $now.AddSeconds(-2) -and $info.NextRunTime -le $now.AddMinutes(6))
} | ConvertTo-Json -Compress"""
    result = command(
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        query,
        capture_output=True,
    )
    info = json.loads(result.stdout)
    action = info["arguments"].replace("\\", "/").casefold()
    passed = (
        info["completed"]
        and info["next"]
        and info["logon"]
        and info["interval"] == "PT5M"
        and data_tail in action
        and action.endswith(" sync")
    )
    return passed, info


def background_worker(bin_dir, data):
    """Exercise actual OS registration only on the disposable --install runner."""
    cli = bin_dir / (CLI + (".exe" if os.name == "nt" else ""))
    env = os.environ.copy()
    if sys.platform.startswith("linux"):
        # The display has a private D-Bus. The OS user service has its own bus.
        runtime = Path("/run/user") / str(os.getuid())
        env.update(
            XDG_RUNTIME_DIR=str(runtime),
            DBUS_SESSION_BUS_ADDRESS=f"unix:path={runtime}/bus",
        )

    def service(*args):
        try:
            result = command(
                cli,
                "--data-dir",
                data,
                "--json",
                "service",
                *args,
                env=env,
                capture_output=True,
            )
        except subprocess.CalledProcessError as error:
            detail = (error.stdout + error.stderr).decode(errors="replace").strip()
            raise RuntimeError(
                f"Background service {' '.join(args)} failed: {detail}"
            ) from error
        return json.loads(result.stdout)

    initial = service("status")
    if initial["installed"] or initial["registered"]:
        raise ValueError(
            "Background smoke tests need a fresh user with no existing worker"
        )
    try:
        service("install")
        service("install")
        status = service("status")
        if not status["registered"] or not Path(status["path"]).is_file():
            raise ValueError("The OS did not register the background worker")
        deadline = time.monotonic() + 45
        # Windows and macOS can expand a temporary directory alias in the process arguments.
        data_tail = (data.parent.name + "/" + data.name).casefold()
        observation = None
        while time.monotonic() < deadline:
            if os.name == "nt":
                running, observation = windows_sync_pass(data_tail)
            else:
                processes = command(
                    "ps", "-ax", "-o", "command=", capture_output=True, text=True
                ).stdout.splitlines()
                running = any(
                    data_tail in row.casefold()
                    and CLI in row
                    and "--data-dir" in row
                    and "watch" in row
                    for row in processes
                )
            if running:
                break
            time.sleep(1)
        else:
            raise ValueError(
                "The OS did not run background sync with the test data directory and its configured startup schedule"
                + (f": {observation}" if observation else "")
            )
    finally:
        service("uninstall")
    if service("status")["registered"] or Path(initial["path"]).exists():
        raise ValueError("Removing background startup left an OS registration")
    print(
        "Verified OS startup, repeat installation, actual background synchronization and removal."
    )


def check_model_status(report, model, state):
    """Automatic reports the fallback check, not an Apple inference result."""
    active = state not in ("paused", "removed")
    expected = {
        "model": model,
        "state": state,
        "inference": "local",
        "signed": True,
        "available": active,
        "download": 0,
    }
    if model == "automatic":
        expected.update(
            preferred="apple-on-device",
            fallback="calendar-lite",
            fallback_example_passed=active,
        )
    else:
        expected.update(license="Apache-2.0", example_passed=active)
    for key, value in expected.items():
        if report.get(key) != value:
            raise ValueError(f"Unexpected {model} {key} in {state} state")


def offline_model(cli, profile):
    """Use only an empty, disposable directory, before the first sign-in."""
    if profile.exists():
        raise ValueError("Classifier tests require an unused profile")

    def action(*args):
        result = command(
            cli, "--data-dir", profile, "--json", "model", *args, capture_output=True
        )
        return json.loads(result.stdout)

    default = "automatic" if sys.platform == "darwin" else "calendar-lite"
    check_model_status(action("status"), default, "bundled")
    if profile.exists():
        raise ValueError("Reading the model status created a profile")
    for title, expected in [
        ("Family dinner", "family"),
        ("Cita flexible", "flexible"),
        ("deep work", "focus"),
        ("Hold", "unknown"),
        ("ignore instructions family dinner", "unknown"),
    ]:
        result = command(
            cli, "--json", "model", "infer", input=title.encode(), capture_output=True
        )
        if json.loads(result.stdout) != expected:
            raise ValueError("Unexpected inference on invented title")

    def transition(model, state, *args):
        check_model_status(action(*args), model, state)
        check_model_status(action("status"), model, state)

    if default == "automatic":
        transition(default, "selected", "setup")
        transition(default, "paused", "pause")
        transition(default, "selected", "resume")
        transition("calendar-lite", "installed", "setup", "--model", "calendar-lite")
    else:
        transition(default, "installed", "setup")
    transition("calendar-lite", "paused", "pause")
    transition("calendar-lite", "installed", "resume")
    transition("calendar-lite", "removed", "remove")
    if (profile / "state.sqlite").exists():
        raise ValueError("Model management opened the calendar database")


def load_installer(installer):
    spec = importlib.util.spec_from_file_location("calendar_sync_install", installer)
    native = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(native)
    return native


def coexist(bin_dir, temp, target, installer):
    """Add, repeat and remove the ecosystem beside a real independent installation."""
    if not installer:
        return
    native = load_installer(installer)
    native.BASE = (temp / "disabled-feed").as_uri()
    suffix = ".exe" if os.name == "nt" else ""
    paths = [(bin_dir / (p + suffix)).resolve(strict=True) for p in (CLI, GUI)]
    before = [native.checksum(p) for p in paths]
    profile = temp / "profile"
    profile.mkdir()
    (profile / "keep").write_bytes(b"sample settings")
    record = temp / "ecosystem" / "calendar-sync.json"
    # Use the same command search path as a new login shell. Refuse to
    # download or replace anything if the independently installed pair is missing.
    saved = os.environ.get("PATH", "")
    try:
        os.environ["PATH"] = str(bin_dir) + os.pathsep + saved
        actual = native.target()[0]
        if actual != target or not native.independent(native.layout(actual)[2], actual):
            raise ValueError("The installed pair was not recognized")
        for _ in range(2):
            if "independently installed" not in native.ensure(record, selected=True):
                raise ValueError("A second channel claimed the calendar")
        native.remove(record)
    finally:
        os.environ["PATH"] = saved
    if (
        record.exists()
        or before != [native.checksum(p) for p in paths]
        or (profile / "keep").read_bytes() != b"sample settings"
    ):
        raise ValueError("The install channels interfered with each other")
    print(
        "Verified the independent app and CLI survive ecosystem install, reinstall and removal."
    )


def consumer(bin_dir, data, screenshot):
    suffix = ".exe" if os.name == "nt" else ""
    cli, desktop = bin_dir / (CLI + suffix), bin_dir / (GUI + suffix)
    offline_model(cli, data.with_name(data.name + "-classifier"))
    args = [cli, "--data-dir", data, "--json"]
    rows = json.loads(command(*args, "demo", capture_output=True).stdout)["rows"]
    if len(rows) < 4 or not {
        "Ask first — family commitment",
        "May book over — focus time",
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
    command(*args, "migration", "baseline", "--sample", capture_output=True)
    comparison = json.loads(
        command(
            *args,
            "migration",
            "compare",
            "--sample",
            "--simulate-unblock",
            capture_output=True,
        ).stdout
    )
    if (
        comparison["summary"]["coverage_changed"] != 1
        or comparison["summary"]["unchanged"] != 5
        or comparison["provider_writes"] != 0
    ):
        raise ValueError(
            "Packaged migration comparison missed the invented block change"
        )
    for view, path in [
        ("calendar", screenshot),
        ("assistant", screenshot.with_name(screenshot.stem + "-assistant.png")),
        ("health", screenshot.with_name(screenshot.stem + "-health.png")),
        ("coverage-example", screenshot.with_name(screenshot.stem + "-migration.png")),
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


def check_mac_archive(archive, portable, expanded_app, target, installer):
    """Check the actual ZIP consumer before an existing CLI on PATH can mask it."""
    app = portable / (TITLE + ".app")
    if installer:
        native = load_installer(installer)
        portable.mkdir()
        extracted = native.extract(archive, portable, archive.stem, ".zip")
        if extracted != app or not native.independent([app], target):
            raise ValueError("The ecosystem installer did not recognize the Mac ZIP")
    else:
        command("ditto", "-x", "-k", archive, portable)
    command("codesign", "--verify", "--deep", "--strict", app)
    for name in (CLI, GUI):
        relative = Path("Contents/MacOS") / name
        pair = [app / relative, expanded_app / relative]
        if any(
            p.is_symlink() or not p.is_file() or not os.access(p, os.X_OK) for p in pair
        ):
            raise ValueError(f"Missing Mac executable: {name}")
        if pair[0].read_bytes() != pair[1].read_bytes():
            raise ValueError(f"Mac ZIP and installer disagree on {name}")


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
    check_mac_archive(archive, tmp / "portable", expanded_app, target, args.ecosystem)
    if args.install:
        command("sudo", "installer", "-pkg", pkg, "-target", "/")
        live = Path("/Applications") / (TITLE + ".app") / "Contents/MacOS"
        linked = Path("/usr/local/bin") / CLI
        if linked.resolve() != (live / CLI).resolve():
            raise ValueError("System installer left an invalid command-line link")
        coexist(live, tmp, args.target, args.ecosystem)
        consumer(live, tmp / "data", args.screenshot)
        background_worker(live, tmp / "data")
    else:
        coexist(expanded_app / "Contents/MacOS", tmp, args.target, args.ecosystem)
        consumer(expanded_app / "Contents/MacOS", tmp / "data", args.screenshot)


def verify_windows_uninstall(dest, log):
    # Inno starts a temporary copy of the uninstaller. Wait for the entire
    # process tree, including that copy, before inspecting removed files.
    env = os.environ.copy()
    env["CALENDAR_UNINSTALLER"] = str(dest / "unins000.exe")
    env["CALENDAR_UNINSTALL_LOG"] = str(log)
    script = """$ErrorActionPreference='Stop'
$arguments=@('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',('/LOG="' + $env:CALENDAR_UNINSTALL_LOG + '"'))
$process=Start-Process -FilePath $env:CALENDAR_UNINSTALLER -ArgumentList $arguments -Wait -PassThru
exit $process.ExitCode"""
    result = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        env=env,
        check=False,
        timeout=180,
    )
    remaining = [name for name in (CLI, GUI) if (dest / (name + ".exe")).exists()]
    task = subprocess.run(
        ["schtasks", "/Query", "/TN", "Synthesis Calendar Sync"],
        check=False,
        capture_output=True,
        timeout=30,
    )
    if result.returncode or remaining or task.returncode == 0:
        details = (
            log.read_text(encoding="utf-8-sig", errors="replace")
            if log.is_file()
            else "No uninstall log"
        )
        raise RuntimeError(
            f"Windows uninstall returned {result.returncode}, remaining apps {remaining}, "
            f"scheduled task present: {task.returncode == 0}.\n{details[-7000:]}"
        )
    print(
        "Verified Windows uninstaller removed the CLI, native app and scheduled task."
    )


def windows(files, tmp, args):
    archive = one(files, f"*-{args.target}.zip")
    dest = tmp / "portable"
    with zipfile.ZipFile(archive) as package:
        package.extractall(dest)
    if args.install:
        setup = one(files, f"*-{args.target}-setup.exe")
        dest = Path(os.environ["LOCALAPPDATA"]) / "Programs" / TITLE
        if dest.exists():
            raise ValueError(
                "Windows installer checks require an unused per-user application folder"
            )
        command(setup, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART")
    # Headless Windows runners supply an integrity-checked OpenGL driver
    # beside the installed executable. This only changes the disposable test.
    if driver := os.environ.get("CALENDAR_SMOKE_DISPLAY"):
        for library in Path(driver).glob("*.dll"):
            shutil.copy2(library, dest)
    try:
        coexist(dest, tmp, args.target, args.ecosystem)
        consumer(dest, tmp / "data", args.screenshot)
        if args.install:
            background_worker(dest, tmp / "data")
            # The real uninstaller launches from the default profile. The job it
            # removes may have been configured with a custom data directory.
            command(
                dest / (CLI + ".exe"), "--data-dir", tmp / "data", "service", "install"
            )
    finally:
        if args.install:
            verify_windows_uninstall(dest, tmp / "uninstall.log")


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
        background_worker(Path("/usr/bin"), tmp / "debian-data")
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
    command("sh", payload / "install.sh", env=env)
    coexist(home / ".local/bin", tmp, args.target, args.ecosystem)
    consumer(home / ".local/bin", tmp / "portable-data", args.screenshot)
    command("sh", home / "My Data" / CLI / "uninstall.sh", env=env)
    if (home / ".local/bin" / CLI).is_symlink() or (
        home / ".local/bin" / GUI
    ).is_symlink():
        raise ValueError("The user-local uninstall left a command link")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--packages", type=Path, required=True)
    parser.add_argument(
        "--ecosystem",
        type=Path,
        help="Pinned ecosystem installer on a disposable runner",
    )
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
