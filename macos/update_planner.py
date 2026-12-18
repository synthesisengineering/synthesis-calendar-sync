"""Repair split planning between scheduled invocations. No provider writes."""

import argparse
import copy
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_health as ui
import install_paired as installer
import paired

MODULE = "google_mesh.py"
BEFORE = "e2581e45595646036987b6c5340f32b8e8b122bb3ad5c410e14332ae94b11f16"
AFTER = "aa0afa50426b503c545d75ed873928e22ce251fe5edb546dd75c50ff6a152633"
FILES = MODULE, "hashes.json", "local.json"


def idle(root, config, role):
    status = mesh.load(root / "status.json")
    g.check(
        status["mode"] == "sync"
        and not status.get("pending")
        and status.get("error")
        in (None, "slot filled during sync", "authority did not confirm begin")
        and status.get("observing", False) is False
        and (config["device"] == config["home"]) == (role == "home")
        and config.get("destination")
        and config["device"]
        == ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip(),
        "check the paired device and last scheduled result",
    )
    # A failed pass may still own the lease. Never clear, refresh or acquire it.
    snapshot = paired.Bridge(config).call("inspect")
    jobs = snapshot["jobs"]
    g.check(
        jobs["active"]
        and jobs["home"] == config["home"]
        and jobs["origin"] != jobs["home"]
        and config["device"] in (jobs["home"], jobs["origin"])
        and jobs["pending"] is None
        and not jobs.get("safety", {}).get("paused")
        and not jobs.get("proposal")
        and not jobs.get("safety", {}).get("bulk"),
        "check the authority and pending work",
    )
    launch = subprocess.check_output(
        ["/bin/launchctl", "print", f"gui/{os.getuid()}/{installer.LABEL}"], text=True
    ).splitlines()
    g.check(
        "\tstate = not running" in launch
        and "\trun interval = 300 seconds" in launch
        and 0 <= time.time() - status["at"] < 240
        and 0 <= time.time() - snapshot["now"] < 30
        and mesh.load(root / "status.json") == status,
        "wait for an idle interval between scheduled runs",
    )


def install(role, expected):
    root = paired.ROOT
    source = Path(__file__).resolve().parent / MODULE
    g.check(expected == AFTER == ui.digest(source), "unexpected planner source")
    with paired.locked([root]):
        original = mesh.load(root / "local.json")
        hashes = mesh.load(root / "hashes.json")
        installer.verify_install(root, original)
        g.check(all(original[k] == v for k, v in hashes.items()), "manifest changed")
        if original["modules"][MODULE] == AFTER:
            print("The verified planner is already present.")
            return
        g.check(original["modules"][MODULE] == BEFORE, "unexpected installed planner")
        updated, updated_hashes = copy.deepcopy(original), copy.deepcopy(hashes)
        for obj in updated, updated_hashes:
            obj["modules"][MODULE] = AFTER
        replacements = {
            MODULE: source.read_bytes(),
            "hashes.json": json.dumps(updated_hashes, sort_keys=True).encode(),
            "local.json": json.dumps(updated, sort_keys=True).encode(),
        }
        g.check(paired.sha(replacements[MODULE]) == AFTER, "source changed")
        idle(root, original, role)
        backup = Path(tempfile.mkdtemp(prefix="before-planner-", dir=root))
        saved = {}
        for name in FILES:
            path = root / name
            g.private(path)
            saved[name] = path.read_bytes()
            installer.checked_file(backup / name, saved[name])
            installer.checked_file(backup / ("incoming-" + name), replacements[name])
        g.check(
            paired.sha(saved[MODULE]) == BEFORE
            and json.loads(saved["local.json"]) == original
            and json.loads(saved["hashes.json"]) == hashes,
            "files changed while preparing update",
        )
        swapped = []
        try:
            for name in FILES:
                first, second = root / name, backup / ("incoming-" + name)
                g.check(
                    first.read_bytes() == saved[name]
                    and second.read_bytes() == replacements[name],
                    "unexpected concurrent update",
                )
                ui.swap(first, second)
                swapped.append((first, second))
            installer.verify_install(root, updated)
            g.check(
                mesh.load(root / "local.json") == updated
                and mesh.load(root / "hashes.json") == updated_hashes,
                "planner verification failed",
            )
        except BaseException:
            for first, second in reversed(swapped):
                ui.swap(first, second)
            installer.verify_install(root, original)
            raise
        print("Updated planner and both manifests. Backup:", backup.name)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True, choices=("home", "travel"))
    parser.add_argument("--install", required=True)
    args = parser.parse_args()
    install(args.device, args.install)
