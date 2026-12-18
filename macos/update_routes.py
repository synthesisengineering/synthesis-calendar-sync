"""Upgrade paired software between ticks. Software installation never grants a route."""

import argparse
import copy
import json
import os
import shutil
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_health as ui
import install_paired as installer
import paired


def manifest(binaries, *, interface_only=False):
    sources = Path(__file__).resolve().parent
    files = {
        name: ui.digest(sources / name)
        for name in (*installer.FILES, "update_routes.py", "install_health.py", "owner_events.py")
    }
    packages = {
        name: ui.digest(binaries / name)
        for name in ((ui.GUI,) if interface_only else (ui.GUI, ui.CLI, ui.REPORTER))
    }
    return paired.pin({"files": files, "packages": packages})


def check_window(device, status, now):
    home = device == "home"
    g.check(
        status["mode"] == "sync"
        and 0 <= now - status["at"] < 240
        and status["expires"] > now + 90
        and status["primary"] is True
        and status["role"] == ("writer" if home else "standby")
        and not status["observing"]
        and not status["pending"]
        and not status.get("settling")
        and "error" not in status
        and (
            not home
            or (
                "writes" in status
                and not status.get("delayed")
                and not status.get("review")
                and all(
                    not any(
                        r[k]
                        for k in (
                            "missing",
                            "new_duplicate_count",
                            "owned_overlap_seconds",
                            "return_copies",
                        )
                    )
                    for r in status["google"]
                )
            )
        ),
        "wait for a clean scheduled check on this Mac",
    )


def check_config(device, local, hashes):
    home = device == "home"
    g.check(
        (local["device"] == local["home"]) == home
        and local["access"] in ("native", "workspace")
        and local.get("destination")
        and (not home or local.get("automaticHandback") is True)
        and len(local["accounts"]) > 0
        and len(set(local["accounts"])) == len(local["accounts"])
        and all(local[k] == v for k, v in hashes.items())
        and local["modules"] == hashes["modules"],
        "wrong role, binding or installation record",
    )


def exchange(root, backup, candidates, config, old):
    swapped = []
    try:
        for original, replacement in candidates:
            added = original.name in (
                "paired_settings.py",
                "paired_guard.py",
            ) and original.name not in old.get("modules", {})
            if added:
                # Atomic create with no replacement, including a racing symlink.
                os.link(replacement, original)
                replacement.unlink()
            else:
                ui.swap(original, replacement)
            swapped.append((original, replacement, added))
        installer.verify_install(root, config)
        g.check(
            mesh.load(root / "local.json") == config
            and mesh.load(root / "hashes.json")["modules"] == config["modules"],
            "manifest readback",
        )
        for path in (
            ui.APP,
            backup / ui.APP.name,
            ui.HEALTH / ui.REPORTER,
            backup / ui.REPORTER,
        ):
            ui.verify(path)
        g.check(
            ui.run(ui.APP / "Contents/MacOS" / ui.CLI, "--version").strip()
            == b"synthesis-calendar-sync 0.1.0-preview.3",
            "application readback",
        )
    except BaseException:
        for original, replacement, added in reversed(swapped):
            if added:
                original.rename(replacement)
            else:
                ui.swap(original, replacement)
        installer.verify_install(root, old, upgrading=True)
        raise


def view_candidates(root, backup, app, old, updated):
    # A presentation-only install cannot replace the keychain command, health
    # reporter or readers. A different scheduled module requires a full release.
    g.check(
        set(old["modules"]) == set(updated["modules"]) == set(installer.FILES),
        "different paired module set",
    )
    changed = {k for k, v in updated["modules"].items() if old["modules"][k] != v}
    g.check(
        changed <= {"paired_guard.py"} and updated["bridgeHash"] == old["bridgeHash"],
        "not a calendar interface update",
    )
    return [
        (app, backup / app.name),
        *((root / k, backup / k) for k in sorted(changed)),
        (root / "hashes.json", backup / "hashes.json"),
        (root / "local.json", backup / "local.json"),
    ]


def install(device, binaries, digest, *, interface_only=False):
    root = paired.ROOT
    g.private(root)
    g.private(ui.HEALTH)
    local = mesh.load(root / "local.json")
    hashes = mesh.load(root / "hashes.json")
    installer.verify_install(root, local, upgrading=True)
    check_config(device, local, hashes)
    g.check(
        manifest(binaries, interface_only=interface_only) == digest,
        "build changed since review",
    )
    if local.get("software") == digest:
        print("This software revision is installed.")
        return
    g.check(
        ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"],
        "wrong Mac",
    )
    app = (Path.home() / ".local/bin" / ui.CLI).resolve(strict=True).parents[2]
    g.check(
        app.parent == Path.home() / "Applications"
        and app.name
        in {
            "Synthesis Calendar.app",
            "Synthesis Calendar Sync.app",
            "Synthesis Calendar Sync Preview 2.app",
        },
        "unknown dashboard",
    )
    ui.APP = app
    reporter = ui.HEALTH / ui.REPORTER
    ui.verify(reporter)
    previous = [
        ui.digest(f)
        for f in (
            reporter,
            app / "Contents/MacOS" / ui.CLI,
            app / "Contents/MacOS" / ui.GUI,
        )
    ]
    backup = Path(tempfile.mkdtemp(dir=paired.BASE, prefix="prior-directions-"))
    ui.package(backup / app.name, binaries, interface_only=interface_only)
    src = reporter if interface_only else binaries / ui.REPORTER
    ui.digest(src)
    shutil.copyfile(src, backup / ui.REPORTER)
    (backup / ui.REPORTER).chmod(0o700)
    if not interface_only:
        ui.run("/usr/bin/codesign", "--force", "--sign", "-", backup / ui.REPORTER)
    ui.verify(backup / ui.REPORTER)
    next_local = copy.deepcopy(local)
    next_hashes = copy.deepcopy(hashes)
    for name in installer.FILES:
        source = Path(__file__).resolve().parent / name
        expected = ui.digest(source)
        installer.checked_file(backup / name, source.read_bytes())
        next_local["modules"][name] = expected
        next_hashes["modules"][name] = expected
    new_bridge = backup / "paired-bridge"
    command = (
        (root / "bin" / ui.CLI)
        if interface_only
        else (backup / app.name / "Contents/MacOS" / ui.CLI)
    )
    installer.checked_file(new_bridge, command.read_bytes(), 0o700)
    ui.verify(new_bridge)
    for record in (next_local, next_hashes):
        record["bridgeHash"] = ui.digest(new_bridge)
        record["software"] = digest
    g.check(
        {
            k: v
            for k, v in local.items()
            if k not in ("modules", "bridgeHash", "software")
        }
        == {
            k: v
            for k, v in next_local.items()
            if k not in ("modules", "bridgeHash", "software")
        },
        "installation cannot change settings",
    )
    for name, obj in (("local.json", next_local), ("hashes.json", next_hashes)):
        installer.checked_file(backup / name, json.dumps(obj).encode())
    candidates = [
        (app, backup / app.name),
        (reporter, backup / ui.REPORTER),
        (root / "bin" / ui.CLI, new_bridge),
    ]
    candidates.extend(
        (root / n, backup / n) for n in (*installer.FILES, "hashes.json", "local.json")
    )
    if interface_only:
        candidates = view_candidates(root, backup, app, local, next_local)
        g.check(
            ui.digest(backup / ui.REPORTER) == previous[0]
            and ui.digest(backup / app.name / "Contents/MacOS" / ui.CLI) == previous[1],
            "helper changed",
        )
    with paired.locked([root]):
        g.check(
            mesh.load(root / "local.json") == local
            and mesh.load(root / "hashes.json") == hashes
            and previous
            == [
                ui.digest(f)
                for f in (
                    reporter,
                    app / "Contents/MacOS" / ui.CLI,
                    app / "Contents/MacOS" / ui.GUI,
                )
            ],
            "other update detected",
        )
        installer.verify_install(root, local, upgrading=True)
        g.check(
            manifest(binaries, interface_only=interface_only) == digest
            and ui.digest(backup / app.name / "Contents/Resources/owner_events.py")
            == ui.digest(installer.SOURCE / "owner_events.py")
            and all(
                ui.digest(backup / name) == ui.digest(installer.SOURCE / name)
                for name in installer.FILES
            ),
            "staged software changed",
        )
        check_window(device, mesh.load(root / "status.json"), int(time.time()))
        exchange(root, backup, candidates, next_local, local)
    if interface_only:
        print(
            "Verified calendar interface. Coordination command, health reporter and signed readers unchanged. Backup:",
            backup.name,
        )
    else:
        print(
            "Verified updated worker, dashboard and reporter. Timer definitions and coordinator unchanged. Backup:",
            backup.name,
        )


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", choices=("home", "travel"))
    parser.add_argument("--binaries", required=True, type=Path)
    parser.add_argument("--install", metavar="VERIFIED_BUILD_DIGEST")
    parser.add_argument(
        "--interface-only",
        action="store_true",
        help="Replace the calendar UI and its owner view projection only",
    )
    args = parser.parse_args()
    folder = args.binaries.resolve(strict=True)
    if args.install:
        if not args.device:
            parser.error("choose the device for installation")
        install(args.device, folder, args.install, interface_only=args.interface_only)
    else:
        print(manifest(folder, interface_only=args.interface_only))
