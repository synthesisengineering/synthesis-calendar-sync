"""Install the reviewed Google group on one Mac. Never replace another job."""

import hashlib
import json
import os
import plistlib
import subprocess
from pathlib import Path

LABEL = "org.Synthesis-Work.Calendar-Sync.GoogleGroup"
HOME = Path.home()
ROOT = (
    HOME / "Library/Application Support/org.Synthesis-Work.Calendar-Sync/google-group"
)
JOB = HOME / "Library/LaunchAgents" / (LABEL + ".plist")
UVX = HOME / ".local/bin/uvx"
SOURCE = Path(__file__).resolve().parent


def require(ok):
    if not ok:
        raise RuntimeError("Installation check failed")


def command(folder, mode):
    return [
        str(UVX),
        "--offline",
        "--from",
        "workspace-mcp@2.1.0",
        "python",
        "-E",
        "-s",
        "-B",
        str(folder / "google_mesh.py"),
        mode,
    ]


def spec():
    return {
        "Label": LABEL,
        "ProgramArguments": command(ROOT, "sync"),
        "ProcessType": "Background",
        "RunAtLoad": True,
        "StartInterval": 300,
        "LimitLoadToSessionType": "Aqua",
    }


def exclusive(path, data):
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    require(path.read_bytes() == data)


def install():
    os.umask(0o077)
    require(
        ROOT.resolve() == ROOT
        and ROOT.stat().st_uid == os.getuid()
        and not ROOT.stat().st_mode & 0o077
        and UVX.is_file()
    )
    require(
        JOB.parent.resolve() == JOB.parent and not JOB.exists() and not JOB.is_symlink()
    )
    require(json.loads((ROOT / "group.json").read_bytes())["stage"] == 0)
    pkgs = {}
    for file in ("google_mesh.py", "google_direction.py"):
        orig = SOURCE / file
        require(orig.resolve() == orig and orig.stat().st_uid == os.getuid())
        data = orig.read_bytes()
        pkgs[file] = hashlib.sha256(data).hexdigest()
        target = ROOT / file
        if target.exists():
            require(target.resolve() == target and target.read_bytes() == data)
        else:
            exclusive(target, data)
    # Check the installed modules against live providers before enabling launchd.
    result = subprocess.run(
        command(ROOT, "audit"), capture_output=True, timeout=180, check=True
    )
    review = json.loads(result.stdout)
    require(review["stage"] == 0 and not review["paused"])
    checks = review["review"]
    require(
        all(
            not checks[name]["lost_minutes"] and not checks[name]["new_duplicate_count"]
            for name in ("personal", "work", "third")
        )
    )
    held = checks["protected"]
    require(held["count"] == held["same_ids"] == held["covered_once"])
    print(json.dumps({"modules": pkgs, "review": checks}), flush=True)
    exclusive(JOB, plistlib.dumps(spec()))
    subprocess.run(["/usr/bin/plutil", "-lint", str(JOB)], check=True)
    subprocess.run(
        ["/bin/launchctl", "bootstrap", f"gui/{os.getuid()}", str(JOB)], check=True
    )
    print("Registered the waiting group job. Each stage requires explicit activation.")


if __name__ == "__main__":
    install()
