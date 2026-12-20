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

import desktop_identity as identity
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
READER = MAC / "MacCalendarReader"
PREVIEW_TOOLS = frozenset({str(CLI), str(READER)})
MANIFESTS = ("hashes.json", "local.json")
# Only the shared presentation module can change in a review update.
MUTABLE = ("paired_guard.py",)
# The authorized upgrade starts at the verified standalone installation.
PACK = "smollm2-135m-12fd25f7"
PACK_FILES = {
    "model.safetensors": "5af571cbf074e6d21a03528d2330792e532ca608f24ac70a143f6b369968ab8c",
    "tokenizer.json": "9ca9acddb6525a194ec8ac7a87f24fbba7232a9a15ffa1af0c1224fcd888e47c",
    "NOTICE.txt": "03c722e5f1a19469252c96d48bb5850c881b1cca9c53b6e6044a8da46d5a8b95",
}
BASELINE = {
    "paired.py": "d028aca0c2abf56c3d3999d93006a13f037fd10329d4024b23c719b72fcb02b9",
    "paired_guard.py": "a4a77c72fda9b702a9880c1965097e98b05d0b546a56c221bd56a866334ad0a2",
    "google_mesh.py": "3027f59464f20440013572c2269e26536de46ecef7965e6299c76d89e6a8b180",
    "google_direction.py": "07525c35aec521eb3dd67694f71d9860f16483397cf778fc657c94380010b010",
    "google_source.py": "7a6c52107081b511b6ab69b1f22d74f60ee925929671859109a6edc434c0b8f7",
    "paired_login.py": "dd979082cbec7e56a8451c8da6aa2c3f3d56f7da1d85fafc57049234a79b9850",
    "paired_settings.py": "c48f8cf94f787974ae448a8771e0fef9273f84228b93f7c55c218903d70ff419",
    "paired_switch.py": "cf4d96a2d5feca75e9a3c780f417a0d6b718e2f9619b30e8d20b70a593963645",
    "install_paired.py": "6660470823272f99f62fdeb1a2bb87870ebd8c64a91749e32842b3e3cfce22d8",
}
PREVIOUS_OWNER = "75e71b41b70d4f1e098650a73bcdcf7493f4e84a728fa136706c9df160f381fe"


REVIEW_HASH = BASELINE["paired_guard.py"]
FIRST_COVERAGE_HASH = "b2d8d31c858497297c5e37b6c8372845cdffd9e34f6136d5c82b9203af6d65f2"
CONTACTS_PURPOSE = "Search names and email addresses in your Mac contacts to suggest guests. You choose whom to invite."


def sealed(binaries):
    return binaries is not None and binaries.suffix == ".app" and binaries.is_dir()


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
            "desktop_identity.py",
        )
    }
    g.check(
        set(installer.FILES) == set(BASELINE)
        and all(programs[k] == BASELINE[k] for k in BASELINE.keys() - set(MUTABLE)),
        "unexpected change to protected worker code",
    )
    if binaries is None:
        g.check(
            MUTABLE == ("paired_guard.py",) and programs[OWNER.name] == PREVIOUS_OWNER,
            "unexpected review update",
        )
        return programs
    if sealed(binaries) or binaries.is_file():
        g.check(
            (sealed(binaries) or binaries.name == ui.GUI)
            and programs[OWNER.name] == PREVIOUS_OWNER,
            "guest desktop needs the verified Review installation",
        )
        if sealed(binaries):
            programs["signedDesktop"] = paired.pin(bundle(binaries))
        else:
            programs[ui.GUI] = ui.digest(binaries)
        return programs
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


def guest_info(app):
    path = app / "Contents/Info.plist"
    props = plistlib.loads(path.read_bytes())
    props["NSContactsUsageDescription"] = CONTACTS_PURPOSE
    return path, props


def stage_guest(
    target, binary, inputs, before, *, signing_from=None, publisher_cli=None
):
    # The classifier is inside the bundled CLI. It is distinct from the
    # separately signed worker in the paired installation.
    dest = target / GUI
    shutil.copyfile(binary, dest)
    g.check(
        ui.digest(dest) == inputs[ui.GUI]
        and (target / OWNER).read_bytes() in dest.read_bytes(),
        "guest editor does not match the installed owner script",
    )
    info, props = guest_info(target)
    info.write_bytes(plistlib.dumps(props))
    if signing_from is not None:
        if publisher_cli is not None:
            shutil.copyfile(publisher_cli, target / CLI)
            g.check(
                ui.digest(target / CLI) == inputs[ui.CLI],
                "publisher CLI changed",
            )
        # A stapled ticket belongs to the previous signature. Retire only
        # the copy in this disposable signing directory.
        ticket = target / "Contents/CodeResources"
        if ticket.exists():
            ticket.rename(target.parent / "previous-ticket")
        identity.sign_copy(target)
        if publisher_cli is not None:
            g.check(
                identity.same_payload(publisher_cli, target / CLI)
                and identity.same_payload(binary, dest),
                "signed executable differs from the reviewed build",
            )
    else:
        # Local ad hoc artifacts are for isolated rehearsals only.
        for path in (dest, target):
            ui.run(
                "/usr/bin/codesign", "--force", "--sign", "-", "--timestamp=none", path
            )
    return checked_guest(
        target,
        before,
        props,
        signed_from=signing_from,
        replace_cli=publisher_cli is not None,
    )


def checked_guest(
    target,
    before,
    props,
    *,
    signed_from=None,
    stapled=False,
    tool_bundles=None,
    replace_cli=False,
):
    after = bundle(target)
    info = target / "Contents/Info.plist"
    allowed = {str(GUI), "Contents/Info.plist", "Contents/_CodeSignature/CodeResources"}
    # Stapler can add a ticket at Contents/CodeResources. The ordinary
    # resource seal remains in Contents/_CodeSignature/CodeResources.
    ticket = "Contents/CodeResources"
    ticket_paths = {ticket} if signed_from is not None else set()
    if ticket_paths and not stapled:
        g.check(ticket not in after, "new signature retained an old ticket")
    if replace_cli:
        g.check(
            signed_from is not None
            and tool_bundles is None
            and str(CLI) in before
            and str(CLI) in after
            and before[str(CLI)][1] == after[str(CLI)][1] == 0o755,
            "unexpected bundled CLI replacement",
        )
        allowed.add(str(CLI))
    # A separately compiled preview can have different CLI and reader code.
    # Only the explicit two-bundle migration can replace those two programs.
    # The signed model and all resources retain their regular checks.
    if tool_bundles is not None:
        g.check(
            stapled
            and signed_from is not None
            and tool_bundles == [paired.pin(before), paired.pin(after)]
            and all(
                name in before
                and name in after
                and before[name][0] != after[name][0]
                and before[name][1] == after[name][1] == 0o755
                for name in PREVIEW_TOOLS
            ),
            "unexpected preview tool migration",
        )
        allowed.update(PREVIEW_TOOLS)
    if signed_from is not None:
        for name in identity.EMBEDDED:
            relative = str(MAC / name)
            if (
                relative not in allowed
                and relative in after
                and relative in before
                and after[relative] != before[relative]
            ):
                g.check(
                    after[relative][1] == before[relative][1]
                    and identity.same_payload(
                        signed_from / relative, target / relative
                    ),
                    "embedded helper changed beyond its signature",
                )
                allowed.add(relative)
    g.check(
        set(after) - ticket_paths == set(before) - ticket_paths
        and (not ticket_paths or ticket not in after or after[ticket][1] == 0o644)
        and all(before[k] == after[k] for k in before.keys() - allowed - ticket_paths)
        and all(after[k][1] == before[k][1] for k in allowed)
        and plistlib.loads(info.read_bytes()) == props
        and (target / OWNER).read_bytes() in (target / GUI).read_bytes(),
        "unexpected desktop change",
    )
    return after


def prepare_signed(app, binary, output, *, publisher_cli=None):
    # Produce one sealed artifact. Re-signing at installation would create
    # another timestamp and invalidate the reviewer's exact digest.
    g.check(
        output.suffix == ".app"
        and not output.exists()
        and not output.is_symlink()
        and output.parent.resolve(strict=True) == output.parent
        and not output.is_relative_to(app)
        and not output.is_relative_to(paired.ROOT)
        and binary.is_file()
        and not binary.is_symlink(),
        "use a new build output outside the installed application",
    )
    inputs = sources(binary)
    if publisher_cli is not None:
        g.check(
            publisher_cli == binary.with_name(ui.CLI)
            and publisher_cli.is_file()
            and not publisher_cli.is_symlink()
            and publisher_cli.resolve() == publisher_cli.absolute()
            and mode(publisher_cli) == 0o755,
            "expected a release CLI beside the desktop",
        )
        identity.verify_distribution(app)
        inputs[ui.CLI] = ui.digest(publisher_cli)
    before = bundle(app)
    with tempfile.TemporaryDirectory(dir=output.parent) as scratch:
        target = Path(scratch) / output.name
        shutil.copytree(app, target, symlinks=True)
        g.check(bundle(target) == before, "desktop copy changed")
        after = stage_guest(
            target,
            binary,
            inputs,
            before,
            signing_from=app,
            publisher_cli=publisher_cli,
        )
        confirmed = sources(binary)
        if publisher_cli is not None:
            confirmed[ui.CLI] = ui.digest(publisher_cli)
            identity.verify_upgrade(app, target)
        g.check(
            bundle(app) == before and confirmed == inputs,
            "source changed before signing completed",
        )
        g.check(not output.exists() and not output.is_symlink(), "output changed")
        target.rename(output)
        g.check(bundle(output) == after, "signed output changed")


def check_identity(previous, candidate, inputs):
    migration = inputs.get("firstSigning")
    if migration is None:
        identity.verify_upgrade(previous, candidate)
    else:
        g.check("signedDesktop" in inputs, "the first signing requires a sealed app")
        identity.verify_first_signing(
            previous, candidate, migration["preview"], migration["team"]
        )


def stage_app(app, target, binaries, inputs, before):
    if sealed(binaries):
        _, props = guest_info(app)
        shutil.copytree(binaries, target, symlinks=True)
        g.check(
            paired.pin(bundle(target)) == inputs["signedDesktop"],
            "signed desktop changed",
        )
        check_identity(app, target, inputs)
        identity.verify_distribution(target)
        identity.verify_notarization(target)
        tool_bundles = inputs.get("previewTools")
        after = checked_guest(
            target,
            before,
            props,
            signed_from=app,
            stapled=True,
            tool_bundles=tool_bundles,
            replace_cli="signedCLIUpgrade" in inputs,
        )
        g.check(paired.pin(after) == inputs["signedDesktop"], "signed desktop changed")
        if "signedCLIUpgrade" in inputs:
            g.check(
                ui.run(target / CLI, "--version").strip()
                == b"synthesis-calendar-sync 0.1.0-preview.3"
                and bundle(target) == after,
                "signed CLI check failed",
            )
        if tool_bundles is not None:
            # Use only the isolated, fully verified programs. Neither command
            # opens an account or requests Calendar access.
            g.check(
                "firstSigning" in inputs
                and ui.run(target / CLI, "--version").strip()
                == b"synthesis-calendar-sync 0.1.0-preview.3"
                and json.loads(ui.run(target / READER, "self-check"))
                == {"self_check": True}
                and bundle(target) == after,
                "signed preview tool check failed",
            )
        return after
    shutil.copytree(app, target, symlinks=True)
    g.check(bundle(target) == before, "desktop copy changed")
    if binaries.is_file():
        return stage_guest(target, binaries, inputs, before)
    info, props = guest_info(target)
    info.write_bytes(plistlib.dumps(props))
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
    allowed = {
        str(GUI),
        str(CLI),
        str(OWNER),
        "Contents/Info.plist",
        "Contents/_CodeSignature/CodeResources",
    }
    g.check(
        set(after) == set(before) | {str(MODEL)} | set(pack_files)
        and pack_files.items() <= after.items()
        and after[str(MODEL)][1] == 0o755
        and all(before[k] == after[k] for k in before.keys() - allowed - {str(MODEL)})
        and all(before[k][1] == after[k][1] for k in allowed)
        and plistlib.loads(info.read_bytes()) == props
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
        (name is None or bundle(folder / name) == app_pin)
        and file_pins(folder, pins) == pins,
        "desktop or paired file readback failed",
    )


def duplicate(folder, app, root, before, old):
    folder.mkdir(mode=0o700)
    if app is not None:
        shutil.copytree(app, folder / app.name, symlinks=True)
    for name, (_, permissions) in old.items():
        installer.checked_file(folder / name, (root / name).read_bytes(), permissions)
    verify_copy(folder, app.name if app is not None else None, before, old)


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


def upgrade(
    device,
    binaries,
    expected=None,
    *,
    preview_hash=None,
    tool_bundles=None,
    cli_bundles=None,
):
    g.check(
        cli_bundles is None
        or (sealed(binaries) and preview_hash is None and tool_bundles is None),
        "CLI update requires a signed-to-signed upgrade",
    )
    g.check(
        tool_bundles is None or (preview_hash is not None and sealed(binaries)),
        "tool replacement requires a sealed first signing",
    )
    g.check(
        preview_hash is None or sealed(binaries),
        "the first signing needs --signed-desktop",
    )

    def reviewed_inputs():
        pins = sources(binaries)
        if cli_bundles is not None:
            g.check(
                len(cli_bundles) == 2
                and cli_bundles[0] != cli_bundles[1]
                and cli_bundles[1] == pins["signedDesktop"]
                and paired.pin(before) in cli_bundles,
                "different reviewed signed bundles",
            )
            pins["signedCLIUpgrade"] = list(cli_bundles)
        if preview_hash is not None:
            pins["firstSigning"] = {"preview": preview_hash, "team": identity.team_id()}
        if tool_bundles is not None:
            g.check(
                tool_bundles == [paired.pin(before), pins["signedDesktop"]],
                "different reviewed preview or release",
            )
            pins["previewTools"] = list(tool_bundles)
        return pins

    root = paired.ROOT
    app = active()
    before = bundle(app)
    inputs = reviewed_inputs()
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
    review_only = binaries is None
    desktop_only = not review_only and (binaries.is_file() or sealed(binaries))
    prior = BASELINE
    if review_only and current["paired_guard.py"][0] == FIRST_COVERAGE_HASH:
        prior = {**BASELINE, "paired_guard.py": FIRST_COVERAGE_HASH}
    if desktop_only:
        # Do not replace or represent a changed checkout module as deployed.
        # Accept only the known deployed version or this exact verified source.
        review_digest = current["paired_guard.py"][0]
        g.check(
            review_digest in (REVIEW_HASH, inputs["paired_guard.py"]),
            "the Review update must be installed first",
        )
        prior = {**BASELINE, "paired_guard.py": review_digest}
    name_in_backup = None if review_only else app.name
    if review_only or desktop_only:
        g.check(
            before.get(str(OWNER), (None,))[0] == PREVIOUS_OWNER
            and str(MODEL) in before
            and all(
                before.get(str(OWNER.parent / PACK / n)) == (h, 0o644)
                for n, h in PACK_FILES.items()
            )
            and all(
                local.get(k) == hashes.get(k) and len(local.get(k, "")) == 64
                for k in ("software", "softwareBase")
            )
            and local["modules"]
            == hashes["modules"]
            == {k: current[k][0] for k in BASELINE},
            "review update requires the verified installed desktop and manifest pair",
        )
    fixed = protected(root, local)
    modules = dict(prior) if desktop_only else {k: inputs[k] for k in BASELINE}
    changed = [k for k in MUTABLE if modules[k] != current[k][0]]
    if desktop_only:
        g.check(
            not changed and local["modules"] == prior == modules,
            "the Review update must be installed first",
        )
    old = {k: current[k] for k in (*changed, *MANIFESTS)}
    installed = (
        local["modules"] == modules and before[str(OWNER)][0] == inputs[OWNER.name]
    )
    baseline = (
        local["modules"] == prior
        and before[str(OWNER)][0] == PREVIOUS_OWNER
        and str(MODEL) in before
        and len(local.get("software", "")) == 64
        and local["software"] == hashes.get("software")
        and hashes.get("modules") == prior
        and (
            MUTABLE
            or (
                len(local.get("softwareBase", "")) == 64
                and local["softwareBase"] == hashes.get("softwareBase")
                and all(
                    before.get(str(OWNER.parent / PACK / n)) == (h, 0o644)
                    for n, h in PACK_FILES.items()
                )
            )
        )
        and all(current[k][0] == prior[k] for k in prior)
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
        after = (
            before
            if review_only
            else stage_app(app, scratch / app.name, binaries, inputs, before)
        )
        # Unchanged modules and owner script also match the previous edition.
        # A second verification must retain the original pre-upgrade digest.
        if installed and before == after:
            baseline = False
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
        if not review_only and not desktop_only:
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
        if cli_bundles is not None:
            g.check(
                paired.pin(before) == cli_bundles[0]
                and before[str(CLI)] != after[str(CLI)],
                "CLI upgrade needs the verified original",
            )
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
        verify_copy(scratch, name_in_backup, after, new)
        unchanged()
        g.check(reviewed_inputs() == inputs, "reviewed source changed")
        if expected is None:
            other = scratch / "simulated"
            duplicate(other, None if review_only else app, root, before, old)
            exchange(
                [
                    (other / k, scratch / k)
                    for k in (*old, name_in_backup)
                    if k is not None
                ],
                lambda: verify_copy(other, name_in_backup, after, new),
                lambda: verify_copy(other, name_in_backup, before, old),
            )
            verify_copy(scratch, name_in_backup, before, old)
            unchanged()
            return digest

        if not review_only:
            # Refuse changed ad hoc executables even with an approved digest.
            check_identity(app, scratch / app.name, inputs)
        window(device, local)
        recovery.jobs(local)
        # Keep a separately verified, write-once copy. No rollback operation
        # consumes this copy, even if a swap is interrupted.
        backup = Path(tempfile.mkdtemp(prefix="before-standalone-", dir=root))
        previous, staged = backup / "previous", backup / "exchange"
        duplicate(previous, None if review_only else app, root, before, old)
        receipt = json.dumps(
            {"app": before, "files": old, "protected": fixed}, sort_keys=True
        )
        installer.checked_file(backup / "sha256.json", receipt.encode(), 0o400)
        duplicate(
            staged, None if review_only else scratch / app.name, scratch, after, new
        )

    if sealed(binaries):
        # Validate the actual staged copy before acquiring the worker lock.
        # Under the lock, compare every byte and mode to this verified tree.
        identity.verify_notarization(staged / app.name)

    def verify():
        g.check(
            active() == app
            and bundle(app) == after
            and file_pins(root, new) == new
            and protected(root, updated[1]) == fixed
            and (backup / "sha256.json").read_text() == receipt,
            "installation or protected files changed",
        )
        verify_copy(previous, name_in_backup, before, old)
        verify_copy(staged, name_in_backup, before, old)

    with paired.locked([root]):
        unchanged()
        verify_copy(previous, name_in_backup, before, old)
        verify_copy(staged, name_in_backup, after, new)
        g.check(reviewed_inputs() == inputs, "source changed before exchange")
        recovery.jobs(local)
        window(device, local)
        pairs = [(root / k, staged / k) for k in old]
        if not review_only:
            check_identity(app, staged / app.name, inputs)
            pairs.append((app, staged / app.name))
        exchange(pairs, verify, unchanged)
    print(
        "Verified the desktop, worker, manifests and protected helpers. Backup:",
        backup.name,
    )
    return digest


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--device", required=True, choices=("home", "travel"))
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--binaries", type=Path)
    target.add_argument(
        "--signed-desktop",
        type=Path,
        help="Verify a pre-signed desktop against the existing Mac identity.",
    )
    target.add_argument(
        "--guest-desktop",
        type=Path,
        help="Update the linked desktop and its Contacts usage description only.",
    )
    target.add_argument(
        "--review-only",
        action="store_true",
        help="Keep the signed app in place. Exchange only the verified review module and its two manifests.",
    )
    parser.add_argument(
        "--transition-from-preview",
        metavar="PREVIEW_CDHASH",
        help="First move from this exact ad hoc preview to a sealed Developer ID desktop. "
        "Contacts and Keychain may require fresh consent. Only with --signed-desktop.",
    )
    parser.add_argument(
        "--replace-preview-tools",
        nargs=2,
        metavar=("PREVIEW_BUNDLE", "SIGNED_BUNDLE"),
        help="Upgrade only the bundled CLI and calendar reader alongside the desktop. "
        "Requires both independently reviewed bundle fingerprints and --transition-from-preview.",
    )
    parser.add_argument(
        "--publisher-cli",
        type=Path,
        help="Include the matching release CLI in a new signed application copy.",
    )
    parser.add_argument(
        "--replace-signed-cli",
        nargs=2,
        metavar=("CURRENT_BUNDLE", "SIGNED_BUNDLE"),
        help="Update the signed desktop and bundled CLI between two verified app fingerprints.",
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--install", metavar="DIGEST")
    mode.add_argument("--rehearse", action="store_true")
    mode.add_argument(
        "--prepare-signed",
        type=Path,
        metavar="NEW_APP",
        help="Sign one new build copy using the configured Developer ID. Never install.",
    )
    args = parser.parse_args()
    if args.publisher_cli and not (args.prepare_signed and args.guest_desktop):
        parser.error("--publisher-cli requires --prepare-signed and --guest-desktop")
    if args.replace_signed_cli and (
        not args.signed_desktop
        or args.transition_from_preview
        or args.replace_preview_tools
    ):
        parser.error("--replace-signed-cli requires a signed-to-signed upgrade")
    if args.transition_from_preview is not None and not args.signed_desktop:
        parser.error("--transition-from-preview requires --signed-desktop")
    if args.replace_preview_tools and not args.transition_from_preview:
        parser.error("--replace-preview-tools requires --transition-from-preview")
    if args.guest_desktop:
        g.check(
            args.guest_desktop.is_file() and not args.guest_desktop.is_symlink(),
            "expected the tested desktop program",
        )
    if args.binaries:
        g.check(args.binaries.is_dir(), "expected a binary folder")
    if args.signed_desktop:
        g.check(
            sealed(args.signed_desktop) and not args.signed_desktop.is_symlink(),
            "expected a sealed application",
        )
    if args.prepare_signed:
        g.check(args.guest_desktop is not None, "select the release desktop executable")
        prepare_signed(
            active(),
            args.guest_desktop,
            args.prepare_signed.absolute(),
            publisher_cli=args.publisher_cli,
        )
        print("Verified the signed build copy. No installed application was changed.")
        return
    source = args.guest_desktop or args.signed_desktop or args.binaries
    digest = upgrade(
        args.device,
        source.resolve(strict=True) if source is not None else None,
        args.install,
        preview_hash=args.transition_from_preview,
        tool_bundles=args.replace_preview_tools,
        cli_bundles=args.replace_signed_cli,
    )
    if args.rehearse:
        if args.transition_from_preview is not None:
            print(
                "First signed upgrade. Contacts and Keychain may ask once on this Mac. "
                "No prompt or grant was handled during rehearsal."
            )
        if source is not None and not sealed(source):
            print(
                "Isolated ad hoc rehearsal only. This cannot verify permission continuity or authorize a desktop replacement."
            )
        print("Verified the isolated exchange and unchanged active installation.")
        print(digest)


if __name__ == "__main__":
    try:
        main()
    except identity.IncompatibleIdentity as error:
        raise SystemExit(str(error)) from None
