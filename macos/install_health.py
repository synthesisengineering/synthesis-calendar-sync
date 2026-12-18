"""Private macOS upgrade for paired Sync health. Never operate the sync jobs."""

import argparse
import base64
import ctypes
import hashlib
import hmac
import json
import os
import plistlib
import shutil
import sqlite3
import subprocess
import tempfile
from pathlib import Path

LIBRARY = Path.home() / "Library"
BASE = LIBRARY / "Application Support/org.Synthesis-Work.Calendar-Sync"
CLOUD = LIBRARY / "Mobile Documents/com~apple~CloudDocs"
APP = Path.home() / "Applications/Synthesis Calendar.app"
if not APP.exists():
    APP = Path.home() / "Applications/Synthesis Calendar Sync.app"
PAIR = BASE / "paired-live"
HEALTH = BASE / "paired-health"
LABEL = "org.Synthesis-Work.Calendar-Sync.Health"
JOB = LIBRARY / "LaunchAgents" / (LABEL + ".plist")
CLI = "synthesis-calendar-sync"
GUI = CLI + "-desktop"
REPORTER = "calendar-health-reporter"


def require(value, reason):
    if not value:
        raise RuntimeError(reason)


def private(path):
    meta = path.stat()
    require(
        path.resolve() == path
        and meta.st_uid == os.getuid()
        and not meta.st_mode & 0o077,
        "private path required",
    )


def digest(path):
    require(path.resolve() == path and path.is_file(), "unexpected file")
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(*args):
    return subprocess.run(
        list(args),
        check=True,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=60,
    ).stdout


def verify(path):
    run("/usr/bin/codesign", "--verify", "--deep", "--strict", path)


def provision(local):
    # Derive a separate health-only key locally. Never copy the enrollment
    # record. Open only the enrollment database, without journals or writes.
    profile = Path(local["profile"])
    db = profile / "device-coordination.sqlite"
    require(
        profile.is_relative_to(BASE / "pilots") and db.is_file(), "unknown enrollment"
    )
    private(db)
    require(not Path(str(db) + "-wal").exists(), "enrollment still changing")
    connection = sqlite3.connect(db.as_uri() + "?mode=ro&immutable=1", uri=True)
    try:
        row = connection.execute(
            "SELECT json_extract(settings,'$.device'), json_extract(settings,'$.transport.Google.owner'),"
            " json_extract(settings,'$.transport.Google.document'), json_extract(settings,'$.transport.Google.key')"
            " FROM local_profile WHERE id=1"
        ).fetchone()
    finally:
        connection.close()
    require(row and row[0] == local["device"], "wrong local enrollment")
    fingerprint = hashlib.sha256()
    for field in ["google-coordination-group-v1", row[1], row[2]]:
        data = field.encode()
        fingerprint.update(len(data).to_bytes(8, "big"))
        fingerprint.update(data)
    group = fingerprint.hexdigest()
    require(hmac.compare_digest(group, local["group"]), "group mismatch")
    raw = base64.urlsafe_b64decode(row[3] + "==")
    require(len(raw) == 32, "invalid enrollment")
    key = hmac.digest(raw, b"scs-paired-health-v1\0" + bytes.fromhex(group), "sha256")
    return {
        "home": local["device"] == local["home"],
        "group": group,
        "key": base64.b64encode(key).decode(),
        "channel": hmac.digest(key, b"folder", "sha256").hex()[:32],
    }


def save(path, data):
    with path.open("xb") as file:
        file.write(data)
        file.flush()
        os.fsync(file.fileno())
    private(path)
    require(path.read_bytes() == data, "write verification failed")


def swap(first, second):
    # macOS RENAME_SWAP exchanges two directories in one filesystem operation.
    syscall = ctypes.CDLL(None, use_errno=True).renamex_np
    syscall.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint)
    syscall.restype = ctypes.c_int
    if syscall(os.fsencode(first), os.fsencode(second), 2) != 0:
        raise OSError(ctypes.get_errno(), "Could not exchange application bundles")


def job_spec():
    return {
        "Label": LABEL,
        "ProgramArguments": [str(HEALTH / REPORTER)],
        "ProcessType": "Background",
        "RunAtLoad": True,
        "StartInterval": 60,
        "LimitLoadToSessionType": "Aqua",
    }


def package(path, binaries, *, interface_only=False):
    verify(APP)
    info = plistlib.loads((APP / "Contents/Info.plist").read_bytes())
    require(
        info["CFBundleIdentifier"] == "org.synthesiswork.CalendarSync"
        and info["CFBundleExecutable"] == GUI
        and info["CFBundleShortVersionString"] == "0.1.0",
        "different app version",
    )
    require(not any(p.is_symlink() for p in APP.rglob("*")), "unexpected app link")
    shutil.copytree(APP, path)
    info.update(
        CFBundleName="Synthesis Calendar", CFBundleDisplayName="Synthesis Calendar"
    )
    (path / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
    mac = path / "Contents/MacOS"
    resources = path / "Contents/Resources"
    resources.mkdir(exist_ok=True)
    owner = Path(__file__).resolve().with_name("owner_events.py")
    shutil.copyfile(owner, resources / owner.name)
    require(digest(resources / owner.name) == digest(owner), "owner actions changed")
    for name in (GUI,) if interface_only else (CLI, GUI):
        src = binaries / name
        require(src.is_file() and src.resolve() == src, "unexpected source")
        shutil.copyfile(src, mac / name)
        run("/usr/bin/codesign", "--force", "--sign", "-", mac / name)
    run("/usr/bin/codesign", "--force", "--sign", "-", path)
    verify(path)
    require(
        digest(mac / "MacCalendarReader")
        == digest(APP / "Contents/MacOS/MacCalendarReader"),
        "reader changed",
    )
    if interface_only:
        require(
            digest(mac / CLI) == digest(APP / "Contents/MacOS" / CLI),
            "calendar command must remain unchanged",
        )
    require(b"preview.3" in run(mac / CLI, "--version"), "wrong version")
    status = json.loads(run(mac / CLI, "--json", "status"))["local_workers"]
    require(
        len(status) == 1
        and status[0]["kind"] == "paired"
        and isinstance(status[0].get("routes"), list)
        and len(status[0]["routes"]) == status[0]["directions"],
        "panel unavailable",
    )
    print("Verified the paired dashboard and unchanged calendar reader.")


def install(binaries, labels):
    for folder in (BASE, CLOUD, APP, JOB.parent, binaries):
        require(
            folder.is_dir() and folder.resolve() == folder,
            "missing or linked directory",
        )
    private(PAIR / "local.json")
    local = json.loads((PAIR / "local.json").read_bytes())
    require(
        run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"],
        "wrong Mac",
    )
    require(
        not os.path.lexists(HEALTH) and not os.path.lexists(JOB),
        "health setup already exists",
    )
    require(
        len(set(labels)) == len(labels)
        and len(labels) >= 2
        and all(s.isprintable() and 0 < len(s) <= 24 and "@" not in s for s in labels),
        "invalid calendar labels",
    )
    identity = provision(local)
    stage = Path(tempfile.mkdtemp(prefix=".health-stage-", dir=BASE))
    original = [digest(APP / "Contents/MacOS" / name) for name in (CLI, GUI)]
    archive = stage / "Backup.noindex" / APP.name
    archive.parent.mkdir(mode=0o700)
    package(archive, binaries)
    program = stage / REPORTER
    require(
        (binaries / REPORTER).resolve() == binaries / REPORTER, "unexpected program"
    )
    shutil.copyfile(binaries / REPORTER, program)
    program.chmod(0o700)
    run("/usr/bin/codesign", "--force", "--sign", "-", program)
    verify(program)
    save(stage / "reporter.json", json.dumps(identity).encode())
    save(stage / "labels.json", json.dumps(labels).encode())
    require(
        not os.path.lexists(HEALTH) and not os.path.lexists(JOB),
        "concurrent installation",
    )
    require(
        original == [digest(APP / "Contents/MacOS" / name) for name in (CLI, GUI)],
        "application changed during staging",
    )
    stage.rename(HEALTH)
    archive = HEALTH / archive.relative_to(stage)
    swapped = created = False
    try:
        swap(APP, archive)
        swapped = True
        verify(APP)
        verify(archive)
        require(
            original
            == [digest(archive / "Contents/MacOS" / name) for name in (CLI, GUI)],
            "backup mismatch",
        )
        save(JOB, plistlib.dumps(job_spec()))
        created = True
        run("/usr/bin/plutil", "-lint", JOB)
        run("/bin/launchctl", "bootstrap", f"gui/{os.getuid()}", JOB)
    except BaseException:
        if created and JOB.read_bytes() == plistlib.dumps(job_spec()):
            JOB.rename(HEALTH / "unregistered.plist")
        if swapped:
            swap(APP, archive)
            verify(APP)
        HEALTH.rename(stage)
        raise
    print(
        "Installed the desktop, CLI and report-only job. Verified the original app backup."
    )


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser()
    parser.add_argument("--binaries", required=True, type=Path)
    parser.add_argument("--labels", nargs="+", required=True)
    args = parser.parse_args()
    install(args.binaries.resolve(), args.labels)
