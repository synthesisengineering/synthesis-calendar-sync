"""Run the installed Rust CLI as separate computers against disposable HTTP calendar services."""

import argparse
import json
import os
import sqlite3
import subprocess
import tempfile
import threading
import time
from collections import Counter
from contextlib import closing
from pathlib import Path
from urllib.request import ProxyHandler, build_opener

from calendars import DAY, OWNER, Calendars, instant


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def until(condition, description, seconds=70):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = condition()
        if value:
            return value
        time.sleep(0.15)
    raise TimeoutError(description)


class Device:
    def __init__(self, binary, root, name, server):
        self.name = name
        self.profile = root / name
        self.command = [str(binary), "--data-dir", str(self.profile), "--json"]
        self.env = dict(
            os.environ,
            SCS_DISPOSABLE_PORT=str(server.server_port),
            SCS_DISPOSABLE_WORKER=name,
        )
        check(
            self.run("status").get("disposable_providers") is True,
            "Use the disposable-providers build",
        )
        # Provision three fictional credentials in a fresh store. This binary's adapter opens
        # only the fixture service; no vault entries or provider sign-in flows are involved.
        with closing(sqlite3.connect(self.profile / "state.sqlite")) as db:
            for provider in ("google", "icloud", "outlook"):
                db.execute(
                    "INSERT INTO accounts(id,value) VALUES(?,?)",
                    (provider, json.dumps({"id": provider, "provider": provider})),
                )
            db.commit()

    def run(self, *command, ok=True, stdin=None):
        p = subprocess.run(
            [*self.command, *command],
            input=stdin,
            env=self.env,
            text=True,
            capture_output=True,
            check=False,
            timeout=180,
        )
        if ok and p.returncode:
            raise RuntimeError(
                f"{self.name} {' '.join(command)}: {p.stdout} {p.stderr}"
            )
        return json.loads(p.stdout or p.stderr)

    def start(self, *command):
        return subprocess.Popen(
            [*self.command, *command],
            stdin=subprocess.DEVNULL,
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

    def state(self):
        return self.run("coordination", "status")


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            process.kill()
    return process.communicate(timeout=5)


def run(binary, root, server, repeat, fault_provider):
    opener = build_opener(ProxyHandler({}))

    def audit():
        with opener.open(server.root + "/audit", timeout=8) as response:
            data = json.load(response)
        for provider, events in data["events"].items():
            keys = [e["key"] for e in events if e["key"]]
            check(len(keys) == len(set(keys)), f"Duplicate owned mirror in {provider}")
        return data

    def owned(result):
        return {
            p: [e for e in rows if e["key"]] for p, rows in result["events"].items()
        }

    def ids(result):
        return {
            p: {e["key"]: e["id"] for e in rows} for p, rows in owned(result).items()
        }

    steps = []

    def step(title, device=None, **details):
        state = device.state() if device else {}
        current = audit()
        steps.append(
            {
                "title": title,
                "writer": state.get("holder"),
                "generation": state.get("generation"),
                "blocks": {k: len(v) for k, v in owned(current).items()},
                "writes": len(current["writes"]),
                **details,
            }
        )
        print(title, flush=True)

    profiles = [
        Device(binary, root, name, server) for name in ("home", "travel", "viewer")
    ]
    home, travel, viewer = profiles
    apple = "icloud/" + server.apple_calendar
    directions = [
        (apple, "outlook/office"),
        ("google/studio", "outlook/office"),
        (apple, "google/studio"),
        ("google/studio", apple),
    ]
    routes = {}
    for source, dest in directions:
        result = home.run(
            "route",
            "add",
            "--from",
            source,
            "--to",
            dest,
            "--policy",
            "guidance",
            "--reason-reader",
            OWNER,
            "--guidance-reader",
            OWNER,
            "--book-over-focus",
        )
        routes[(source, dest)] = result["id"]
    family_route = routes[directions[0]]
    focus_route = routes[directions[1]]
    review = home.run("migration", "review", family_route)
    choir = next(r for r in review["rows"] if r["title"] == "Community choir rehearsal")
    check(
        len(choir["candidates"]) == 2 and choir["state"] == "possible_duplicate",
        "Overlapping foreign events need review",
    )
    legacy = next(c for c in choir["candidates"] if c["title"] == "Busy")
    meeting = next(
        c for c in choir["candidates"] if c["title"] == "Museum trustee meeting"
    )
    relation = home.run("migration", "confirm", legacy["id"])["relation"]
    home.run("migration", "undo", relation)
    review = home.run("migration", "review", family_route)
    choir = next(r for r in review["rows"] if r["title"] == "Community choir rehearsal")
    home.run(
        "migration",
        "confirm",
        next(c["id"] for c in choir["candidates"] if c["title"] == "Busy"),
    )
    home.run("migration", "independent", meeting["id"])
    check(not audit()["writes"], "Migration review changed a calendar")
    step(
        "Review a legacy Busy block and a separate invitation",
        home,
        confirmed_and_undone=True,
        provider_mutations=0,
        confirmed_source=choir["title"],
        preserved_invitation=meeting["title"],
    )

    # An old approved direction must remain read-only after the profile enters observation.
    home.run("migration", "leave", "--confirm")
    for route in routes.values():
        receipt = home.run("preview", route)
        home.run("enable", route, "--approval", receipt["approval"])
    home.run("migration", "observe")
    home.run("sync")
    home.run("sync", family_route)
    check(
        "error"
        in home.run(
            "edit-title",
            "--calendar",
            "outlook/office",
            "--event",
            "independent",
            "--revision",
            '"1"',
            "--confirm",
            stdin="Should never travel",
            ok=False,
        ),
        "Observer allowed an edit",
    )
    home.run("pause", family_route)
    check(
        "error" in home.run("route", "remove", family_route, "--confirm", ok=False),
        "Observer allowed retirement",
    )
    check(not audit()["writes"], "Observation mutated an existing approved calendar")
    step("Attempt sync, edit and retirement in observation", home, provider_mutations=0)
    home.run("migration", "leave", "--confirm")
    home.run(
        "enable",
        family_route,
        "--approval",
        home.run("preview", family_route)["approval"],
    )
    travel.run("migration", "leave", "--confirm")
    for device in profiles:
        device.run(
            "coordination",
            "attach",
            "--device",
            device.name,
            "--local",
            str(root / "authority"),
            "--lease-seconds",
            "9",
        )
    home.run("coordination", "enroll", "home")
    home.run("coordination", "enroll", "travel")
    home.run("migration", "leave", "--confirm")
    travel.run("coordination", "pull")
    # Warm classification separately on the two worker profiles. These requests only read calendars.
    travel.run("preview")
    for device in (home, travel):
        check(
            len(device.run("route", "list")["routes"]) == len(directions),
            "Shared route import did not match",
        )
    home.run("coordination", "claim")
    check(home.state()["holder"] == "home", "Home did not acquire ownership")
    check(viewer.state()["role"] == "viewer", "A new viewer could elect itself")
    step("Home is the sync computer; Travel is an enrolled standby", home)
    server.capture = fault_provider
    provider_label = {"google": "Google", "icloud": "iCloud", "outlook": "Outlook"}[
        fault_provider
    ]
    processes = []
    try:
        watch = travel.start("watch", "--interval", "15")
        processes.append(watch)
        worker = home.start("sync")
        processes.append(worker)
        if not server.committed.wait(35):
            stop(worker)
            raise RuntimeError(
                f"Home did not reach the {provider_label} create; state={home.state()} audit={audit()['writes']}"
            )
        before_crash = audit()
        committed = before_crash["writes"][-1]
        key, remote_id = committed["key"], committed["id"]
        check(
            committed["action"] == "create" and committed["device"] == "home",
            "Expected a committed Home create",
        )
        server.invisible.add(key)
        interrupted_at = time.monotonic()
        stop(worker)
        server.release_response.set()
        step(
            f"Home stops after {provider_label} saves the block and before its receipt arrives",
            home,
            lost_receipt_id=remote_id,
        )
        until(
            lambda: travel.state()["holder"] == "travel",
            "Standby did not take over automatically",
        )
        takeover_seconds = round(time.monotonic() - interrupted_at, 2)
        # Let the watch finish its first pass before driving repeated ambiguous readbacks.
        until(
            lambda: travel.state().get("pending", 0) >= 1,
            "Expected a durable outstanding write",
        )
        stop(watch)
        step(
            "Travel takes over automatically and checks the missing receipt",
            travel,
            takeover_seconds=takeover_seconds,
            lease_seconds=9,
            poll_seconds=15,
        )
        full_poll_at = time.monotonic()
        travel_generation = travel.state()["generation"]
        for _ in range(repeat):
            if time.monotonic() >= full_poll_at:
                blocked = travel.run("sync")
                full_poll_at = time.monotonic() + 2
            else:
                blocked = travel.run("sync", key.split("-")[1])
            check(
                any(
                    r["state"] == "pending_readback" and r["pending_readback"] > 0
                    for r in blocked.get("synced", [])
                ),
                f"Retry failed to check the uncertain write: {blocked}",
            )
        receipts = [w for w in audit()["writes"] if w["key"] == key]
        check(
            travel.state()["generation"] == travel_generation,
            "An actively polling standby lost ownership while the provider readback was pending",
        )
        check(len(receipts) == 1, "A retry reissued a create with an unknown outcome")
        step(
            "Ambiguous readbacks hold the original write",
            travel,
            retries=repeat,
            creates_for_interrupted_block=len(receipts),
        )
        server.invisible.discard(key)
        travel.run("sync")
        result = audit()
        check(
            len(owned(result)["outlook"]) == 2,
            "Expected one family and one focus block in Outlook",
        )
        check(
            all(ids(result)[p] for p in ("google", "icloud", "outlook")),
            "Every adapter must have a real destination block",
        )
        check(
            ids(result)[fault_provider][key] == remote_id,
            "Recovery replaced the saved item",
        )
        check(
            travel.state()["pending"] == 0,
            "Positive provider readback did not settle the missing receipt",
        )
        stable = ids(result)
        labels = [
            {
                "id": e["id"],
                "title": e["data"]["subject"],
                "start": e["data"]["start"]["dateTime"],
                "end": e["data"]["end"]["dateTime"],
            }
            for e in owned(result)["outlook"]
        ]
        step(
            f"Travel recovers the same {provider_label} item and completes all three destinations",
            travel,
            outlook=labels,
            recovered_item_id=remote_id,
        )
        writes_before = len(audit()["writes"])
        home.run("sync", ok=False)
        choice = home.state()["conflict"]
        check(
            choice and choice["requester"] == "home",
            "Home did not present the returning-device choice",
        )
        home.run("sync")
        check(
            home.state()["conflict"] == choice,
            "A repeated refresh replaced the existing handback choice",
        )
        home.run("coordination", "handback", "travel")
        home.run("sync")
        check(
            home.state()["conflict"] is None
            and travel.state()["generation"] == travel_generation,
            "Keeping Travel resurfaced the choice or changed its generation",
        )
        check(
            home.state()["holder"] == "travel"
            and len(audit()["writes"]) == writes_before,
            "Returning Home stole the role",
        )
        step("Home returns; Travel keeps syncing while the owner chooses", travel)
        # Hold a real conditional Outlook PATCH before it reaches server state. The current writer
        # may go offline with this request in flight as the owner asks Home to take over.
        focus = next(e for e in owned(result)["outlook"] if focus_route in e["key"])
        server.cloud_original(
            "google",
            "focus",
            "Write the coast trail handbook",
            instant(17),
            instant(18),
        )
        server.delay_key = focus["key"]
        stale = travel.start("sync", focus_route)
        processes.append(stale)
        check(
            server.delay_started.wait(20),
            "The controlled Outlook update did not reach the transport",
        )
        home.run("coordination", "handback", "home")
        server.cloud_original(
            "google",
            "focus",
            "Write the coast trail handbook",
            instant(17, 30),
            instant(18, 30),
        )
        before_late = len(audit()["writes"])
        home.run("sync", focus_route, ok=False)
        check(
            len(audit()["writes"]) == before_late,
            "New writer sent a conflicting change ahead of the issued update",
        )
        server.deliver.set()
        stale.communicate(timeout=20)
        home.run("sync")
        result = audit()
        check(
            ids(result) == stable, "Moving the event replaced an owned provider object"
        )
        moved = next(e for e in owned(result)["outlook"] if e["id"] == focus["id"])
        check(
            moved["data"]["start"]["dateTime"].startswith(instant(17, 30)[:-1]),
            "Late request restored an obsolete time",
        )
        step(
            "Owner hands sync back to Home; a delayed Travel update settles in order",
            home,
            new_focus_start=moved["data"]["start"]["dateTime"],
            same_focus_id=focus["id"],
        )
        with server.lock:
            del server.records["google"]["focus"]
        home.run("sync")
        result = audit()
        check(
            len(owned(result)["outlook"]) == 1 and not owned(result)["icloud"],
            "Cancellation left stale copies",
        )
        check(
            {e["id"] for e in result["events"]["outlook"] if not e["key"]}
            == {"legacy", "independent"},
            "Foreign entries changed",
        )
        check(
            all(w["key"] for w in result["writes"]),
            "The app mutated an unowned provider event",
        )
        duplicates = [
            k
            for k, v in Counter(
                (w["provider"], w["key"])
                for w in result["writes"]
                if w["action"] == "create"
            ).items()
            if v > 1
        ]
        check(not duplicates, "Duplicate create appeared in provider history")
        step(
            "Home propagates the cancellation and preserves both foreign entries",
            home,
            preserved=["Busy", "Museum trustee meeting"],
            duplicate_creates=len(duplicates),
        )
        observed_at = len(result["writes"])
        home.run("migration", "observe")
        travel.run("sync", ok=False)
        home.run("sync")
        check(
            len(audit()["writes"]) == observed_at,
            "A peer wrote after shared observation",
        )
        step("Shared observation stops both computers", home, additional_writes=0)
        return {
            "date": DAY,
            "test_calendar_service": "Loopback Google, Outlook and CalDAV HTTP fixtures",
            "workers": "Separate Rust CLI processes and private profiles on one computer",
            "approval": "Disposable calendars only",
            "interrupted_provider": fault_provider,
            "takeover_seconds": takeover_seconds,
            "steps": steps,
            "outlook": labels,
            "provider_writes": result["writes"],
            "duplicate_creates": len(duplicates),
            "lost_receipt_retries": repeat,
        }
    finally:
        server.release_response.set()
        server.deliver.set()
        for process in processes:
            stop(process)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--retries", type=int, default=100)
    parser.add_argument(
        "--interrupt-provider",
        choices=["google", "icloud", "outlook"],
        default="outlook",
    )
    args = parser.parse_args()
    check(args.retries > 0, "Choose a positive number of recovery attempts")
    server = Calendars()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory(prefix="calendar-device-proof-") as root:
            result = run(
                args.binary.resolve(),
                Path(root),
                server,
                args.retries,
                args.interrupt_provider,
            )
            args.report.write_text(
                json.dumps(result, indent=2) + "\n", encoding="utf-8"
            )
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
