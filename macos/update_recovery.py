"""Install the bounded read and report exchange between healthy scheduled runs."""

import argparse
import copy
import json
import os
import plistlib
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_health as ui
import install_paired as installer
import paired
import update_routes as routes

MODULE = "paired.py"
BEFORE = "8ae887d9f19c4e9505e8fe39dcffa69f47b3519395be827e78fd058a9045642a"
AFTER = "fc05df89dc142e49efe57d378a5046e446ed5ad313e30d8cf5cdf49552b14b9b"
MANIFESTS = ("hashes.json", "local.json")


def build(binaries):
    source = Path(__file__).resolve().parent
    files = {
        name: ui.digest(source / name)
        for name in (
            *installer.FILES,
            "update_routes.py",
            "install_health.py",
            "update_recovery.py",
        )
    }
    g.check(files[MODULE] == AFTER, "unexpected worker source")
    files[ui.REPORTER] = ui.digest(binaries / ui.REPORTER)
    return paired.pin(files)


def jobs(local):
    args = installer.arguments(local)
    spec = dict(
        ui.job_spec(), Label=installer.LABEL, ProgramArguments=args, StartInterval=300
    )
    for path, expected in ((installer.JOB, spec), (ui.JOB, ui.job_spec())):
        g.check(
            path.resolve() == path and plistlib.loads(path.read_bytes()) == expected,
            "timer changed",
        )
        label = expected["Label"]
        launch = (
            ui.run("/bin/launchctl", "print", f"gui/{os.getuid()}/{label}")
            .decode()
            .splitlines()
        )
        g.check(
            f"\trun interval = {expected['StartInterval']} seconds" in launch
            and "\tstate = not running" in launch
            and (label != installer.LABEL or "\tlast exit code = 0" in launch),
            "wait for a clean interval between jobs",
        )


def authority(device, local, status, snapshot, now):
    routes.check_window(device, status, now)
    active = snapshot["jobs"]
    g.check(
        0 <= now - snapshot["now"] < 25
        and active["active"]
        and active["home"] == active["holder"] == local["home"]
        and active["origin"] != active["home"]
        and local["device"] == active["home" if device == "home" else "origin"]
        and active["generation"] == status["generation"]
        and active["expires"] > now + 90
        and 0 <= now - active["last_pass"] < 390
        and not active["running"]
        and active["pending"] is None
        and not active.get("proposal")
        and not active.get("safety", {}).get("paused")
        and not active.get("safety", {}).get("bulk")
        and not status.get("handback")
        and not status.get("recovered")
        and not status.get("gap_minutes")
        and not status.get("unresolved"),
        "wait for a completed primary pass and idle matching pair",
    )


def install(device, binaries, expected):
    root = paired.ROOT
    reporter = ui.HEALTH / ui.REPORTER
    for folder in (root, ui.HEALTH):
        g.private(folder)
    g.check(build(binaries) == expected, "build changed")
    paths = {k: root / k for k in (MODULE, *MANIFESTS)}
    paths[ui.REPORTER] = reporter
    for path in paths.values():
        g.private(path)
    old = {name: path.read_bytes() for name, path in paths.items()}
    hashes, local = (json.loads(old[name]) for name in MANIFESTS)
    routes.check_config(device, local, hashes)
    g.check(
        ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"],
        "wrong Mac",
    )
    installer.verify_install(root, local)
    ui.verify(reporter)
    ui.verify(binaries / ui.REPORTER)
    candidate = {
        MODULE: (installer.SOURCE / MODULE).read_bytes(),
        ui.REPORTER: (binaries / ui.REPORTER).read_bytes(),
    }
    g.check(
        paired.sha(candidate[MODULE]) == AFTER
        and paired.sha(candidate[ui.REPORTER]) == ui.digest(binaries / ui.REPORTER),
        "source changed",
    )
    if all(old[k] == v for k, v in candidate.items()):
        print("Both recovery components are already installed.")
        return
    g.check(
        local["modules"][MODULE] == paired.sha(old[MODULE]) == BEFORE,
        "unexpected installed worker",
    )
    updated = copy.deepcopy(local)
    next_hashes = copy.deepcopy(hashes)
    for name, record in zip(MANIFESTS, (next_hashes, updated), strict=True):
        record["modules"][MODULE] = AFTER
        candidate[name] = json.dumps(record, sort_keys=True).encode()
    # The bridge may wait on its remote service. Never hold the sync lock
    # during that call. Recheck the snapshot age and timer results under lock.
    status = mesh.load(root / "status.json")
    routes.check_window(device, status, int(time.time()))
    snapshot = paired.Bridge(local).call("inspect")
    authority(device, local, status, snapshot, int(time.time()))
    backup = Path(tempfile.mkdtemp(prefix="before-recovery-", dir=root))
    staged = {}
    for name in paths:
        mode = 0o700 if name == ui.REPORTER else 0o600
        installer.checked_file(backup / name, old[name], mode)
        staged[name] = backup / ("incoming-" + name)
        installer.checked_file(staged[name], candidate[name], mode)
    ui.verify(staged[ui.REPORTER])
    ui.verify(backup / ui.REPORTER)
    with paired.locked([root]):
        installer.verify_install(root, local)
        g.check(
            build(binaries) == expected
            and (binaries / ui.REPORTER).read_bytes() == candidate[ui.REPORTER]
            and all(
                path.resolve() == path
                and path.read_bytes() == old[k]
                and (backup / k).read_bytes() == old[k]
                and staged[k].read_bytes() == candidate[k]
                for k, path in paths.items()
            ),
            "concurrent update or backup mismatch",
        )
        jobs(local)
        g.check(mesh.load(root / "status.json") == status, "new scheduled check")
        authority(device, local, status, snapshot, int(time.time()))
        swapped = []
        try:
            for name, path in paths.items():
                ui.swap(path, staged[name])
                swapped.append(name)
            installer.verify_install(root, updated)
            ui.verify(reporter)
            g.check(
                all(
                    path.read_bytes() == candidate[k]
                    and staged[k].read_bytes() == old[k]
                    for k, path in paths.items()
                ),
                "recovery update readback",
            )
        except BaseException:
            for name in reversed(swapped):
                ui.swap(paths[name], staged[name])
            installer.verify_install(root, local)
            ui.verify(reporter)
            raise
    print("Verified recovery worker, both manifests and reporter. Backup:", backup.name)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", choices=("home", "travel"), required=True)
    parser.add_argument("--binaries", required=True, type=Path)
    parser.add_argument("--install", metavar="VERIFIED_BUILD_DIGEST")
    args = parser.parse_args()
    directory = args.binaries.resolve(strict=True)
    if args.install:
        install(args.device, directory, args.install)
    else:
        print(build(directory))
