"""Cut over a quiescent pair exactly once. The caller already holds all three local locks."""

import json
import os
import plistlib
import subprocess
from pathlib import Path
from zoneinfo import ZoneInfo

import google_direction as g
import google_mesh as mesh
import install_paired as installer
import paired


def launch(*args):
    return subprocess.run(
        ["/bin/launchctl", *args], check=True, capture_output=True, timeout=30
    ).stdout


def preflight(local, state, now):
    jobs = state["jobs"]
    g.check(
        jobs
        and jobs["origin"] == local["device"] != local["home"] == jobs["home"]
        and not jobs["active"]
        and jobs["holder"] is None
        and not jobs["pending"]
        and jobs["verified"] is not None
        and 0 <= now - jobs["verified"] < state["status"]["lease_seconds"] - 120,
        "need a fresh Home readback",
    )
    domain = f"gui/{os.getuid()}"
    g.check(
        plistlib.loads(installer.JOB.read_bytes())["ProgramArguments"]
        == installer.arguments(local),
        "paired job command changed",
    )
    launch("print", domain + "/" + installer.LABEL)
    jobs_to_stop = []
    for suffix in paired.LABELS:
        name = "org.Synthesis-Work.Calendar-Sync." + suffix
        path = Path.home() / "Library/LaunchAgents" / (name + ".plist")
        g.private(path)
        data = path.read_bytes()
        spec = plistlib.loads(data)
        expected = (
            [
                str(Path.home() / ".local/bin/uvx"),
                "--offline",
                "--from",
                "workspace-mcp@2.1.0",
                "python",
                "-E",
                "-s",
                "-B",
                str(mesh.ROOT / "google_mesh.py"),
                "sync",
            ]
            if suffix == "GoogleGroup"
            else [
                "/usr/bin/open",
                "-g",
                "-n",
                "-W",
                str(
                    Path.home() / "Applications/Synthesis Calendar Sync — Personal.app"
                ),
                "--args",
                "sync",
            ]
        )
        g.check(
            spec["Label"] == name
            and spec["ProgramArguments"] == expected
            and spec.get("StartInterval") == 300
            and not spec.get("KeepAlive"),
            "unexpected standalone timer",
        )
        state_text = launch("print", domain + "/" + name)
        g.check(
            b"state = not running" in state_text and b"pid = " not in state_text,
            "wait for idle job",
        )
        jobs_to_stop.append((name, path, data))
    return domain, jobs_to_stop


def switch(local, bridge, export_state, connect, solo_disabled):
    state = bridge.call("inspect")
    zone = ZoneInfo(local["zone"])
    services = connect(local, zone)
    view = mesh.read_window(services, zone, state["now"])
    portable = export_state(local, state["now"], view[0][0])
    cfg, states, zone = paired.bind(portable, local)
    report, ops = paired.inspect_google(
        view, portable, cfg, states, services, zone, state["now"]
    )
    result = paired.send_icloud(local, portable, view[0][0], zone, state["now"])
    paired.ready(report, ops, result)
    expected = state["sequence"]
    state = bridge.call("inspect")
    g.check(
        state["sequence"] == expected and state["jobs"]["journal"] == portable,
        "receipts changed since staging",
    )
    domain, stop = preflight(local, state, state["now"])
    saved = paired.ROOT / ("before-" + str(expected))
    saved.mkdir(mode=0o700)
    originals = [
        mesh.CONFIG,
        mesh.BEFORE,
        mesh.ROOT / "prior-series.json",
        *(mesh.ledger(i) for i in range(3)),
        paired.PERSONAL / "ownership.json",
        paired.PERSONAL / "route.json",
    ]
    archive = {}
    for path in originals:
        g.private(path)
        data = path.read_bytes()
        installer.checked_file(saved / path.name, data)
        archive[path] = data
    for _, path, data in stop:
        installer.checked_file(saved / path.name, data)
    installer.checked_file(saved / "checkpoint.sha256", paired.pin(portable).encode())
    g.check(
        all(path.read_bytes() == data for path, data in archive.items()),
        "local state changed",
    )
    stopped = []
    activation_attempted = False
    try:
        g.atomic(mesh.CONFIG, dict(json.loads(archive[mesh.CONFIG]), paused=True))
        ledger = paired.PERSONAL / "ownership.json"
        g.atomic(ledger, dict(json.loads(archive[ledger]), enabled=False))
        for name, path, data in stop:
            g.check(path.read_bytes() == data, "job changed before cutover")
            launch("bootout", domain + "/" + name)
            stopped.append(path)
            path.rename(saved / ("disabled-" + path.name))
        solo_disabled()
        local["frozen"] = paired.pin(portable)
        g.atomic(paired.ROOT / "local.json", local)
        # If the write reply is lost, neither old job may restart. Inspect the
        # authoritative record before deciding whether any intervention is needed.
        activation_attempted = True
        bridge.call("activate")
        result = bridge.call("inspect")
        g.check(
            result["jobs"]["holder"] == local["home"]
            and result["jobs"]["active"]
            and result["jobs"]["journal"] == portable,
            "check group after activation",
        )
    except Exception:
        if not activation_attempted:
            for file in (mesh.CONFIG, paired.PERSONAL / "ownership.json"):
                g.atomic(file, json.loads(archive[file]))
            for path in stopped:
                disabled = saved / ("disabled-" + path.name)
                if disabled.exists():
                    g.check(not os.path.lexists(path), "another timer was installed")
                    disabled.rename(path)
                launch("bootstrap", domain, path)
        raise
