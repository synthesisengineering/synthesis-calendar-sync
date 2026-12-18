"""Upgrade the linked desktop and approved worker code between paired checks.

Rehearsal reads the installed software and stages the entire change in isolation.
Only --install uses the worker lock, local service status and cached health checks.
Neither path runs a coordinator, calendar provider or scheduled command.
"""

import argparse
import json
import os
import plistlib
import shutil
import stat
import tempfile
import time
from pathlib import Path

import google_direction as g
import google_mesh as mesh
import install_health as ui
import install_paired as installer
import paired
import update_diagnostics as diagnostics
import update_recovery as recovery
import update_routes as routes

MAC = Path("Contents/MacOS")
OWNER = Path("Contents/Resources/owner_events.py")
CLI, GUI = MAC / ui.CLI, MAC / ui.GUI
MODEL = MAC / "CalendarLanguageModel"
MANIFESTS = ("hashes.json", "local.json")
MUTABLE = ("paired.py", "paired_guard.py", "google_mesh.py")
# The authorized upgrade starts at the verified standalone installation.
PACK = "smollm2-135m-12fd25f7"
PACK_FILES = {
    "model.safetensors": "5af571cbf074e6d21a03528d2330792e532ca608f24ac70a143f6b369968ab8c",
    "tokenizer.json": "9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c",
    "NOTICE.txt": "03c722e5f1a19469252c96d48bb5850c881b1cca9c53b6e6044a8da46d5a8b95",
}
BASELINE = {
    "paired.py": "0411fd04a4d7665e4bbfdb2c0d14972a6b11542ef268541799dfb5519b4006ca",
    "paired_guard.py": "e375ad3f79c6b2914a525c3ff6193b1420b59d6c55b32afca114dbae2036e865",
    "google_mesh.py": "aa0afa50426b503c545d75ed873928e22ce251fe5edb546dd75c50ff6a152633",
    "google_direction.py": "07525c35aec521eb3dd67694f71d9860f16483397cf778fc657c94380010b010",
    "google_source.py": "7a6c52107081b511b6ab69b1f22d74f60ee925929671859109a6edc434c0b8f7",
    "paired_login.py": "dd979082cbec7e56a8451c8da6aa2c3f3d56f7da1d85fafc57049234a79b9850",
    "paired_settings.py": "c48f8cf94f787974ae448a8771e0fef9273f84228b93f7c55c218903d70ff419",
    "paired_switch.py": "cf4d96a2d5feca75e9a3c780f417a0d6b718e2f9619b30e8d20b70a593963645",
    "install_paired.py": "6660470823272f99f62fdeb1a2bb87870ebd8c64a91749e32842b3e3cfce22d8",
}
PREVIOUS_OWNER = "9339b504453f7183576c0d208c05538c9f3ab014fe55eb13259a06439028adcf"


def sources(binaries):
    programs = {
        name: ui.digest(installer.SOURCE / name)
        for name in (
            *installer.FILES,
            OWNER.name,
            "install_health.py",
            "update_routes.py",
            "update_recovery.py",
            "update_diagnostics.py",
            "update_standalone.py",
        )
    }
    g.check(
        set(installer.FILES) == set(BASELINE)
        and all(programs[k] == BASELINE[k] for k in BASELINE.keys() - set(MUTABLE)),
        "unexpected change to protected worker code",
    )
    for name in (ui.CLI, ui.GUI, MODEL.name):
        programs[name] = ui.digest(binaries / name)
    pack = binaries / PACK
    g.check(
        pack.is_dir()
        and not pack.is_symlink()
        and {p.name for p in pack.iterdir()} == set(PACK_FILES),
        "incomplete offline package",
    )
    for filename, expected in PACK_FILES.items():
        path = pack / filename
        g.check(
            not path.is_symlink() and path.is_file() and ui.digest(path) == expected,
            "unverified model data",
        )
        programs[f"{PACK}/{filename}"] = expected
    return programs


def active():
    link = Path.home() / ".local/bin" / ui.CLI
    app = diagnostics.active_app()
    g.check(
        link.parent.resolve() == link.parent
        and link.lstat().st_uid == os.getuid()
        and Path(os.path.abspath(link.parent / os.readlink(link))) == app / CLI
        and app.stat().st_uid == os.getuid()
        and not app.stat().st_mode & 0o022,
        "untrusted command link or application",
    )
    return app


def mode(path):
    return stat.S_IMODE(path.stat().st_mode)


def bundle(app):
    hashes = diagnostics.app_pin(app)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    g.check(
        info["CFBundleIdentifier"] == "org.synthesiswork.CalendarSync"
        and info["CFBundleExecutable"] == ui.GUI
        and info["CFBundleShortVersionString"] == "0.1.0"
        and str(MAC / "MacCalendarReader") in hashes
        and all(str(p) in hashes for p in (GUI, CLI, OWNER)),
        "unexpected desktop installation",
    )
    return {name: (digest, mode(app / name)) for name, digest in hashes.items()}


def protected(root, local):
    inspection = root / "bin/calendar-inspect"
    reporter = ui.HEALTH / ui.REPORTER
    helper = root / paired.APP.name
    for path in (
        root,
        root / "bin",
        ui.HEALTH,
        inspection,
        reporter,
        root / "bin" / ui.CLI,
    ):
        g.private(path)
    installer.verify_install(root, local)
    ui.verify(inspection)
    ui.verify(reporter)
    g.check(ui.digest(inspection) == local["inspectionHash"], "inspector changed")
    paths = (
        root / "bin" / ui.CLI,
        inspection,
        reporter,
        installer.JOB,
        ui.JOB,
        *(root / name for name in BASELINE if name not in MUTABLE),
    )
    return {
        "signed_helper": diagnostics.app_pin(helper),
        "unchanged": {p.name: (ui.digest(p), mode(p)) for p in paths},
    }


def stage_app(app, target, binaries, inputs, before):
    shutil.copytree(app, target, symlinks=True)
    g.check(bundle(target) == before, "desktop copy changed")
    for src, relative in (
        (installer.SOURCE / OWNER.name, OWNER),
        (binaries / ui.CLI, CLI),
        (binaries / ui.GUI, GUI),
        (binaries / MODEL.name, MODEL),
    ):
        dest = target / relative
        shutil.copyfile(src, dest)
        if relative == MODEL:
            dest.chmod(0o755)
        g.check(ui.digest(dest) == inputs[src.name], "source copy changed")
    pack_files = {}
    for filename in PACK_FILES:
        relative = OWNER.parent / PACK / filename
        dest = target / relative
        dest.parent.mkdir(exist_ok=True)
        shutil.copyfile(binaries / PACK / filename, dest)
        dest.chmod(0o644)
        pack_files[str(relative)] = (inputs[f"{PACK}/{filename}"], 0o644)
    # The desktop embeds the exact owner script it is willing to execute.
    g.check(
        (target / OWNER).read_bytes() in (target / GUI).read_bytes(),
        "desktop and owner actions were built from different sources",
    )
    for path in (target / CLI, target / GUI, target / MODEL, target):
        ui.run("/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", path)
    after = bundle(target)
    allowed = {str(GUI), str(CLI), str(OWNER), "Contents/_CodeSignature/CodeResources"}
    g.check(
        set(after) == set(before) | {str(MODEL)} | set(pack_files)
        and pack_files.items() <= after.items()
        and after[str(MODEL)][1] == 0o755
        and all(before[k] == after[k] for k in before.keys() - allowed - {str(MODEL)})
        and all(before[k][1] == after[k][1] for k in allowed)
        and after[str(OWNER)][0] == inputs[OWNER.name],
        "desktop identity, reader or permissions changed",
    )
    return after


def window(device, local):
    status = mesh.load(paired.ROOT / "status.json")
    peer = mesh.load(ui.HEALTH / "peer.json")
    diagnostics.window(device, local, status, peer, int(time.time()))
    check = peer["check"]
    home = device == "home"
    routing = status["routing"]
    coverage = status if home else check["coverage"]
    # Require the local policy and the peer to agree. Never invent a route.
    edges = routing["directions"]
    expected = (local.get("routing") or {}).get(
        "directions", check["routing"]["directions"]
    )
    g.check(
        type(status["pending"]) is int
        and status["pending"] == 0
        and status["observing"] is False
        and status["generation"] > 0
        and not check.get("pending")
        and check["routing"] == routing
        and routing["calendars"] == len(local["accounts"])
        and edges == expected
        and len({tuple(edge) for edge in edges}) == len(edges) == 7
        and (not home or check["coverage"] is None)
        and coverage.get("protected") == 7
        and not coverage.get("review_routes")
        and all(
            coverage[k] == 0 for k in ("delayed", "gap_minutes", "review", "unresolved")
        )
        and len(coverage["google"]) == routing["calendars"]
        and all(
            row[k] == 0
            for row in coverage["google"]
            for k in (
                "missing",
                "new_duplicate_count",
                "owned_overlap_seconds",
                "return_copies",
            )
        ),
        "wait for seven healthy matching directions and no pending changes",
    )


def file_pins(folder, names):
    pins = {}
    for name in names:
        path = folder / name
        g.private(path)
        pins[name] = (ui.digest(path), mode(path))
    return pins


def verify_copy(folder, name, app_pin, pins):
    g.check(
        bundle(folder / name) == app_pin and file_pins(folder, pins) == pins,
        "desktop or paired file readback failed",
    )


def duplicate(folder, app, root, before, old):
    folder.mkdir(mode=0o700)
    shutil.copytree(app, folder / app.name, symlinks=True)
    for name, (_, permissions) in old.items():
        installer.checked_file(folder / name, (root / name).read_bytes(), permissions)
    verify_copy(folder, app.name, before, old)


def identities(a, b):
    return tuple((p.st_dev, p.st_ino) for p in (a.lstat(), b.lstat()))


def exchange(pairs, verify, restored):
    # A lost reply can occur on either exchange. Retry only while both file
    # identities prove that the requested reversal has not already happened.
    planned = [(a, b, identities(a, b)) for a, b in pairs]
    try:
        for a, b, before in planned:
            g.check(identities(a, b) == before, "component changed during installation")
            ui.swap(a, b)
        verify()
    except BaseException:
        remaining = []
        for a, b, before in reversed(planned):
            for _ in range(3):
                state = identities(a, b)
                if state != before[::-1]:
                    break
                try:
                    ui.swap(a, b)
                except OSError:
                    continue
            if identities(a, b) != before:
                remaining.append(a.name)
        g.check(
            not remaining,
            "could not verify complete rollback. Keep the verified backup.",
        )
        restored()
        raise


def upgrade(device, binaries, expected=None):
    root = paired.ROOT
    app = active()
    inputs = sources(binaries)
    before = bundle(app)
    current = file_pins(root, (*BASELINE, *MANIFESTS))
    hashes, local = (mesh.load(root / name) for name in MANIFESTS)
    routes.check_config(device, local, hashes)
    g.check(
        ui.run("/usr/sbin/scutil", "--get", "LocalHostName").decode().strip()
        == local["device"]
        and all(
            hashes[k] == local[k] for k in ("inspectionHash", "bridgeHash", "appleHash")
        ),
        "wrong Mac or helper binding",
    )
    fixed = protected(root, local)
    modules = {k: inputs[k] for k in BASELINE}
    changed = [k for k in MUTABLE if modules[k] != current[k][0]]
    old = {k: current[k] for k in (*changed, *MANIFESTS)}
    installed = (
        local["modules"] == modules and before[str(OWNER)][0] == inputs[OWNER.name]
    )
    baseline = (
        local["modules"] == BASELINE
        and before[str(OWNER)][0] == PREVIOUS_OWNER
        and str(MODEL) in before
        and len(local.get("software", "")) == 64
        and local["software"] == hashes.get("software")
        and all(current[k][0] == BASELINE[k] for k in BASELINE)
    )
    g.check(installed or baseline, "unexpected starting installation")

    def unchanged():
        g.check(
            active() == app
            and bundle(app) == before
            and file_pins(root, current) == current
            and protected(root, local) == fixed,
            "installed software changed",
        )

    with tempfile.TemporaryDirectory(prefix="standalone-check-") as directory:
        scratch = Path(directory).resolve()
        after = stage_app(app, scratch / app.name, binaries, inputs, before)
        # Bind the review to this Mac's exact app, both signed programs, all
        # settings and protected files. Pin the signed PREVIOUS desktop too.
        # The CLI and inspector are independent components with different builds.
        origin = (
            paired.pin([before, current]) if baseline else local.get("softwareBase")
        )
        g.check(
            isinstance(origin, str)
            and len(origin) == 64
            and (baseline or hashes.get("softwareBase") == origin),
            "unverified previous version",
        )
        records = [
            {
                k: v
                for k, v in doc.items()
                if k not in ("modules", "software", "softwareBase")
            }
            for doc in (hashes, local)
        ]
        modes = {name: permissions for name, (_, permissions) in current.items()}
        digest = paired.pin(
            [device, app.name, inputs, after, fixed, records, modes, origin]
        )
        g.check(
            expected is None or expected == digest, "different reviewed installation"
        )
        # Never execute a changed command in the installation path.
        g.check(
            ui.run(scratch / app.name / CLI, "--version").strip()
            == b"synthesis-calendar-sync 0.1.0-preview.3",
            "unexpected command version",
        )
        g.check(
            ui.run(scratch / app.name / MODEL, "self-check").strip() == b"ok",
            "offline model helper self check",
        )
        if installed and local.get("software") == digest:
            g.check(
                before == after and hashes.get("software") == digest,
                "different installed desktop",
            )
            unchanged()
            print("Already installed and verified.")
            return digest
        g.check(baseline, "unexpected software revision")
        updated = [
            dict(doc, modules=modules, software=digest, softwareBase=origin)
            for doc in records
        ]
        data = {k: (installer.SOURCE / k).read_bytes() for k in changed}
        g.check(
            all(paired.sha(data[k]) == modules[k] for k in changed),
            "worker copy changed",
        )
        for name, doc in zip(MANIFESTS, updated, strict=True):
            data[name] = json.dumps(doc, sort_keys=True).encode()
        for name, content in data.items():
            installer.checked_file(scratch / name, content, old[name][1])
        new = {k: (paired.sha(v), old[k][1]) for k, v in data.items()}
        verify_copy(scratch, app.name, after, new)
        unchanged()
        g.check(sources(binaries) == inputs, "reviewed source changed")
        if expected is None:
            other = scratch / "simulated"
            duplicate(other, app, root, before, old)
            exchange(
                [(other / k, scratch / k) for k in (app.name, *old)],
                lambda: verify_copy(other, app.name, after, new),
                lambda: verify_copy(other, app.name, before, old),
            )
            verify_copy(scratch, app.name, before, old)
            unchanged()
            return digest

        window(device, local)
        recovery.jobs(local)
        # Keep a separately verified, write-once copy. No rollback operation
        # consumes this copy, even if a swap is interrupted.
        backup = Path(tempfile.mkdtemp(prefix="before-standalone-", dir=root))
        previous, staged = backup / "previous", backup / "exchange"
        duplicate(previous, app, root, before, old)
        receipt = json.dumps(
            {"app": before, "files": old, "protected": fixed}, sort_keys=True
        )
        installer.checked_file(backup / "sha256.json", receipt.encode(), 0o400)
        duplicate(staged, scratch / app.name, scratch, after, new)

    def verify():
        g.check(
            active() == app
            and bundle(app) == after
            and file_pins(root, new) == new
            and protected(root, updated[1]) == fixed
            and (backup / "sha256.json").read_text() == receipt,
            "installation or protected files changed",
        )
        verify_copy(previous, app.name, before, old)
        verify_copy(staged, app.name, before, old)

    with paired.locked([root]):
        unchanged()
        verify_copy(previous, app.name, before, old)
        verify_copy(staged, app.name, after, new)
        g.check(sources(binaries) == inputs, "source changed before exchange")
        recovery.jobs(local)
        window(device, local)
        exchange(
            [*((root / k, staged / k) for k in old), (app, staged / app.name)],
            verify,
            unchanged,
        )
    print(
        "Verified the desktop, worker, manifests and protected helpers. Backup:",
        backup.name,
    )
    return digest


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True, choices=("home", "travel"))
    parser.add_argument("--binaries", type=Path, required=True)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--install", metavar="DIGEST")
    mode.add_argument("--rehearse", action="store_true")
    args = parser.parse_args()
    digest = upgrade(args.device, args.binaries.resolve(strict=True), args.install)
    if args.rehearse:
        print("Verified the isolated exchange and unchanged active installation.")
        print(digest)


if __name__ == "__main__":
    main()
