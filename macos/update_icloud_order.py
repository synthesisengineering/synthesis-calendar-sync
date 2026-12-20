"""Repair only the paired move planner. No provider access during rehearsal."""

import argparse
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
import update_standalone as package

MODULE = "paired.py"
BEFORE = "742fff6d8535cb2c188710018692c1ff46a576cd88d05c170365e2ef78aeb2d6"
AFTER = package.BASELINE[MODULE]
FILES = MODULE, *package.MANIFESTS
CONFLICT = "calendar identity, access or receipt mismatch"


def idle(local, report):
    worker = dict(
        ui.job_spec(),
        Label=installer.LABEL,
        ProgramArguments=installer.arguments(local),
        StartInterval=300,
    )
    launch = (
        ui.run("/bin/launchctl", "print", f"gui/{os.getuid()}/{installer.LABEL}")
        .decode()
        .splitlines()
    )
    g.check(
        installer.JOB.resolve() == installer.JOB
        and plistlib.loads(installer.JOB.read_bytes()) == worker
        and "\tstate = not running" in launch
        and "\trun interval = 300 seconds" in launch
        and report["mode"] == "sync"
        and 0 <= time.time() - report["at"] < 210
        and report.get("error") in (None, CONFLICT)
        and not any(report.get(k) for k in ("pending", "settling", "observing"))
        and mesh.load(paired.ROOT / "status.json") == report,
        "wait for a fresh idle interval after the paired check",
    )


def settled(role, local, report, peer, snapshot, now):
    # A stopped preview has no coverage report. Only repair that particular
    # failure in place. Do not elect a writer or clear an outstanding intent.
    jobs = snapshot["jobs"]
    journal = jobs["journal"]
    config, _, _ = paired.bind(journal, local)
    graph = paired.settings.report(config["routing"])
    check = peer["check"]
    home = role == "home"
    g.check(
        0 <= now - snapshot["now"] < 25
        and jobs["active"]
        and not jobs["running"]
        and jobs["pending"] is None
        and jobs["home"] == local["home"] != jobs["origin"]
        and local["device"] == jobs["home" if home else "origin"]
        and jobs["holder"] == jobs["home"]
        and not jobs.get("proposal")
        and not jobs.get("safety", {}).get("bulk")
        and not jobs.get("safety", {}).get("paused")
        and len({tuple(edge) for edge in graph["directions"]})
        == len(graph["directions"])
        == 7
        and len(config["protected"]) == 7
        and len(graph["protected"]) == 3
        and peer["group"] == local["group"]
        and peer["home"] is (not home)
        and 0 <= now - check["at"] < 510
        and not check.get("pending"),
        "check the paired authority, seven directions and pending work",
    )
    if report.get("error") == CONFLICT and home:
        g.check(
            check["signal"] == "failed"
            or (
                check["signal"] == "standby"
                and check.get("generation") == jobs["generation"]
                and check.get("routing") == graph
            ),
            "unexpected peer during repair",
        )
    else:
        # Travel is upgraded only after a normal successful Home pass.
        package.window(role, local)
        g.check(
            report["generation"] == jobs["generation"] and report["routing"] == graph,
            "paired status changed",
        )


def run(role, expected=None):
    root = paired.ROOT
    pin = package.file_pins(root, FILES)
    local, hashes = (mesh.load(root / f) for f in ("local.json", "hashes.json"))
    routes.check_config(role, local, hashes)
    g.check(
        ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"]
        and local["inspectionHash"] == ui.digest(root / "bin/calendar-inspect"),
        "wrong device or changed inspector",
    )
    ui.verify(root / "bin/calendar-inspect")
    installer.verify_install(root, local)
    source = Path(__file__).resolve().parent / MODULE
    module = source.read_bytes()
    before = {
        **package.BASELINE,
        MODULE: BEFORE,
        "paired_guard.py": package.REVIEW_HASH,
    }
    after = {**before, MODULE: AFTER}
    g.check(
        paired.sha(module) == AFTER and local["modules"] in (before, after),
        "check installed and candidate worker versions",
    )
    if local["modules"] == after:
        print("Installed planner verified.")
        return
    content = {MODULE: module}
    for name, record in zip(package.MANIFESTS, (hashes, local), strict=True):
        content[name] = json.dumps(dict(record, modules=after), sort_keys=True).encode()
    new = {k: (paired.sha(v), pin[k][1]) for k, v in content.items()}
    inputs = {
        f: ui.digest(Path(__file__).resolve().parent / f)
        for f in (
            "update_icloud_order.py",
            "update_standalone.py",
            "update_routes.py",
            "install_health.py",
            *installer.FILES,
        )
    }
    approval = paired.pin([role, inputs, pin, new])
    g.check(expected is None or expected == approval, "different rehearsal")

    def stage(folder):
        folder.mkdir(mode=0o700)
        for name in FILES:
            installer.checked_file(folder / name, content[name], pin[name][1])
        package.verify_copy(folder, None, None, new)

    def swap(target, folder):
        def verify():
            package.verify_copy(target, None, None, new)
            package.verify_copy(folder, None, None, pin)
            if target == root:
                installer.verify_install(root, mesh.load(root / "local.json"))

        package.exchange(
            [(target / f, folder / f) for f in FILES],
            verify,
            lambda: package.verify_copy(target, None, None, pin),
        )

    if expected is None:
        with tempfile.TemporaryDirectory(prefix="order-check-") as work:
            target, candidate = (
                Path(work).resolve() / n for n in ("copy", "candidate")
            )
            package.duplicate(target, None, root, None, pin)
            stage(candidate)
            swap(target, candidate)
            package.verify_copy(root, None, None, pin)
        print("Rehearsal passed.", approval)
        return approval
    report = mesh.load(root / "status.json")
    idle(local, report)
    snapshot = paired.Bridge(local).call("inspect")
    peer = mesh.load(ui.HEALTH / "peer.json")
    settled(role, local, report, peer, snapshot, time.time())
    with paired.locked([root]):
        installer.verify_install(root, local)
        package.verify_copy(root, None, None, pin)
        backup = Path(tempfile.mkdtemp(prefix="before-move-order-", dir=root))
        package.duplicate(backup / "previous", None, root, None, pin)
        candidate = backup / "exchange"
        stage(candidate)
        idle(local, report)
        g.check(
            0 <= time.time() - snapshot["now"] < 25
            and peer == mesh.load(ui.HEALTH / "peer.json")
            and all(ui.digest(source.parent / k) == v for k, v in inputs.items()),
            "freshness, peer or source changed",
        )
        swap(root, candidate)
    print("Updated one module and two manifests. Backup:", backup.name)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", choices=("home", "travel"), required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--rehearse", action="store_true")
    mode.add_argument("--install")
    args = parser.parse_args()
    run(args.device, args.install)
