"""Update the bundled command and passive checks between two healthy ticks."""

import argparse
import copy
import fcntl
import json
import os
import plistlib
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_health as ui
import install_paired as installer
import paired
import update_recovery as recovery
import update_routes as routes

COMMAND = Path("Contents/MacOS") / ui.CLI
MODULE = "paired.py"
FILES = (MODULE, "hashes.json", "local.json")


def build(binaries):
    files = {
        name: ui.digest(installer.SOURCE / name)
        for name in (
            *installer.FILES,
            "install_health.py",
            "update_routes.py",
            "update_recovery.py",
            "update_diagnostics.py",
        )
    }
    files[ui.CLI] = ui.digest(binaries / ui.CLI)
    return paired.pin(files)


def confirm(cli):
    # Never open an enrolled profile in this test. An empty, locked profile
    # distinguishes a passive inspection from a competing update.
    with tempfile.TemporaryDirectory(prefix="check-command-") as td:
        base = Path(td).resolve()
        live, health = base / "paired-live", base / "paired-health"
        live.mkdir(mode=0o700)
        health.mkdir(mode=0o700)
        now = int(time.time())
        g.atomic(live / "local.json", {"home": "one", "device": "one", "group": "test"})
        g.atomic(
            live / "status.json", {"mode": "sync", "at": now - 5, "error": "fixture"}
        )
        routing = {
            "calendars": 3,
            "protected": [0],
            "revision": 0,
            "directions": [[0, 1], [0, 2], [0, 3], [1, 0], [1, 2], [2, 0], [2, 1]],
        }
        g.atomic(
            health / "peer.json",
            {
                "home": False,
                "group": "test",
                "check": {
                    "signal": "standby",
                    "at": now - 3,
                    "generation": 9,
                    "primary": True,
                    "expires": now + 500,
                    "coverage": None,
                    "routing": routing,
                },
            },
        )
        args = [str(cli), "--json", "--data-dir", str(base)]
        (row,) = json.loads(ui.run(*args, "status"))["local_workers"]
        g.check(
            row["state"] == "failed" and row["directions"] == 7 and row["healthy"] == 0,
            "failed check not reported",
        )
        with (base / "sync.lock").open("a+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            for action in ("inspect", "begin"):
                p = subprocess.run(
                    [*args, "coordination", "workers"],
                    input=json.dumps({"action": {"op": action}}).encode(),
                    capture_output=True,
                    timeout=10,
                    check=False,
                )
                output = p.stderr + p.stdout
                g.check(
                    p.returncode
                    and (b"Another update is running" in output) == (action == "begin")
                    and (
                        action == "begin"
                        or b"No such file" in output
                        or b"retired pilot" in output
                    ),
                    "inspection and writer exclusion test failed",
                )


def app_pin(app):
    g.check(
        app.resolve() == app and not any(p.is_symlink() for p in app.rglob("*")),
        "unexpected app link",
    )
    ui.verify(app)
    return {
        str(p.relative_to(app)): ui.digest(p) for p in app.rglob("*") if p.is_file()
    }


def stage(app, target, binaries):
    before = app_pin(app)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    g.check(
        info["CFBundleIdentifier"] == "org.synthesiswork.CalendarSync"
        and info["CFBundleExecutable"] == ui.GUI,
        "unexpected desktop app",
    )
    cli = binaries / ui.CLI
    ui.verify(cli)
    g.check(b"preview.3" in ui.run(cli, "--version"), "unexpected command")
    shutil.copytree(app, target)
    shutil.copyfile(cli, target / COMMAND)
    g.check(ui.digest(target / COMMAND) == ui.digest(cli), "command copy changed")
    ui.run("/usr/bin/codesign", "--force", "--sign", "-", target / COMMAND)
    ui.run("/usr/bin/codesign", "--force", "--sign", "-", target)
    after = app_pin(target)
    allowed = {
        str(COMMAND),
        "Contents/MacOS/" + ui.GUI,
        "Contents/_CodeSignature/CodeResources",
    }
    g.check(
        before.keys() == after.keys()
        and all(before[k] == after[k] for k in before.keys() - allowed),
        "unexpected application change",
    )
    confirm(target / COMMAND)
    return before, after


def window(device, local, status, peer, now):
    routes.check_window(device, status, now)
    check = peer["check"]
    home = device == "home"
    g.check(
        peer["group"] == local["group"]
        and peer["home"] is not home
        and type(peer["home"]) is bool
        and check["primary"] is True
        and check["signal"] == ("standby" if home else "checked")
        and check["generation"] == status["generation"]
        and check["expires"] > now + 90
        and 0 <= now - check["at"] < 510
        and not any(
            status.get(k)
            for k in ("gap_minutes", "unresolved", "handback", "recovered")
        ),
        "wait for fresh matching primary and standby",
    )
    if not home:
        coverage = check["coverage"]
        g.check(
            bool(coverage)
            and not any(
                coverage[k] for k in ("delayed", "gap_minutes", "review", "unresolved")
            ),
            "check primary coverage",
        )


def exchange(pairs, inspector, staged, verify):
    os.link(staged, inspector)
    done = []
    try:
        for old, new in pairs:
            ui.swap(old, new)
            done.append((old, new))
        verify()
    except BaseException:
        for old, new in reversed(done):
            ui.swap(old, new)
        os.rename(inspector, staged.with_name("rolled-back-inspector"))
        raise


def active_app():
    home = Path.home()
    link = home / ".local/bin" / ui.CLI
    g.check(link.is_symlink(), "missing installed command link")
    binary = link.resolve(strict=True)
    app = binary.parent.parent.parent
    g.check(
        app.parent == home / "Applications"
        and app.name
        in {
            "Synthesis Calendar.app",
            "Synthesis Calendar Sync.app",
            "Synthesis Calendar Sync Preview 2.app",
        }
        and binary == app / COMMAND
        and binary.is_file(),
        "unrecognized active calendar command",
    )
    return app


def rehearse(binaries):
    app = active_app()
    with tempfile.TemporaryDirectory(prefix="test-diagnostics-") as temp:
        before, _ = stage(app, Path(temp).resolve() / app.name, binaries)
        g.check(active_app() == app and app_pin(app) == before, "active app changed")


def install(device, binaries, expected):
    root = paired.ROOT
    app = active_app()
    inspector = root / "bin/calendar-inspect"
    for d in (root, ui.HEALTH, root / "bin"):
        g.private(d)
    g.check(build(binaries) == expected, "build changed")
    paths = {k: root / k for k in FILES}
    for path in paths.values():
        g.private(path)
    old = {k: path.read_bytes() for k, path in paths.items()}
    local, hashes = (json.loads(old[name]) for name in ("local.json", "hashes.json"))
    routes.check_config(device, local, hashes)
    g.check(
        ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"],
        "wrong Mac",
    )
    installer.verify_install(root, local)
    new = (installer.SOURCE / MODULE).read_bytes()
    if "inspectionHash" in local:
        g.check(
            ui.digest(inspector) == local["inspectionHash"] == ui.digest(app / COMMAND)
            and new == old[MODULE],
            "different installed update",
        )
        confirm(app / COMMAND)
        print("Already installed and verified.")
        return
    g.check(
        not os.path.lexists(inspector) and paired.sha(old[MODULE]) == recovery.AFTER,
        "unexpected starting version",
    )
    backup = Path(tempfile.mkdtemp(prefix="before-diagnostics-", dir=root))
    other = backup / app.name
    before, after = stage(app, other, binaries)
    incoming = backup / "incoming-inspector"
    installer.checked_file(incoming, (other / COMMAND).read_bytes(), 0o700)
    ui.verify(incoming)
    updated = copy.deepcopy(local)
    next_hashes = copy.deepcopy(hashes)
    candidate = {MODULE: new}
    for name, record in (("local.json", updated), ("hashes.json", next_hashes)):
        record["modules"][MODULE] = paired.sha(new)
        record["inspectionHash"] = after[str(COMMAND)]
        candidate[name] = json.dumps(record, sort_keys=True).encode()
    staged = {k: backup / ("incoming-" + k) for k in paths}
    for k in paths:
        installer.checked_file(staged[k], candidate[k])

    def verify():
        installer.verify_install(root, updated)
        g.check(
            ui.digest(inspector) == updated["inspectionHash"]
            and active_app() == app
            and app_pin(app) == after
            and app_pin(other) == before
            and all(
                paths[k].read_bytes() == candidate[k]
                and staged[k].read_bytes() == old[k]
                for k in paths
            ),
            "installation or backup mismatch",
        )

    with paired.locked([root]):
        installer.verify_install(root, local)
        g.check(
            build(binaries) == expected
            and active_app() == app
            and app_pin(app) == before
            and app_pin(other) == after
            and ui.digest(incoming) == after[str(COMMAND)]
            and all(
                paths[k].resolve() == paths[k]
                and paths[k].read_bytes() == old[k]
                and staged[k].read_bytes() == candidate[k]
                for k in paths
            ),
            "concurrent update",
        )
        recovery.jobs(local)
        window(
            device,
            local,
            mesh.load(root / "status.json"),
            mesh.load(ui.HEALTH / "peer.json"),
            int(time.time()),
        )
        exchange(
            [(app, other), *((paths[k], staged[k]) for k in paths)],
            inspector,
            incoming,
            verify,
        )
    confirm(app / COMMAND)
    print(
        "Verified installed command, inspector, scheduled module and two manifests. Backup:",
        backup.name,
    )


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True, choices=("home", "travel"))
    parser.add_argument("--binaries", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--install")
    mode.add_argument("--rehearse", action="store_true")
    args = parser.parse_args()
    directory = args.binaries.resolve(strict=True)
    if args.install:
        install(args.device, directory, args.install)
    else:
        if args.rehearse:
            rehearse(directory)
            print("Isolated app signature, failure and concurrent inspection verified.")
        print(build(directory))
