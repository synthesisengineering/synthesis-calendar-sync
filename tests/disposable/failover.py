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
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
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
            if command[:2] in (
                ("coordination", "google-pair-code"),
                ("coordination", "google-join"),
            ):
                raise RuntimeError(
                    f"{self.name} failed to complete the private pairing request"
                )
            raise RuntimeError(
                f"{self.name} {' '.join(command)}: {p.stdout} {p.stderr}"
            )
        return json.loads(p.stdout or p.stderr)

    def start(self, *command, stdout=subprocess.PIPE):
        return subprocess.Popen(
            [*self.command, *command],
            stdin=subprocess.DEVNULL,
            env=self.env,
            stdout=stdout,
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


def completed_writer_poll(path):
    with path.open(encoding="utf-8") as reports:
        for line in reports:
            if line.endswith("\n"):
                report = json.loads(line)
                if report.get("synced") or report.get("errors"):
                    return report
    return None


def run(binary, root, server, repeat, fault_provider, transport="local"):
    opener = build_opener(ProxyHandler({}))

    def documents():
        with opener.open(server.root + "/audit/coordination", timeout=8) as response:
            return json.load(response)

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
    google = transport == "google"
    if google:
        for device in profiles:
            signed = device.run(
                "coordination", "google-sign-in", "--client-id", "fixture"
            )
            check(
                signed["google_signed_in"] and not signed["attached"],
                "Sign-in must leave the profile unpaired",
            )
        created = home.run(
            "coordination", "google-create", "--device", "home", "--lease-seconds", "9"
        )
        check(
            created["transport"] == "google" and "pairing_code" not in created,
            "Creation disclosed a pairing key or did not attach Google",
        )
        code = home.run("coordination", "google-pair-code")["pairing_code"]
        server.documents.sensitive.update((code, code.rsplit(".", 1)[-1]))
        group, key = code.rsplit(".", 1)
        wrong = group + "." + ("B" if key.startswith("A") else "A") + key[1:]
        refused = viewer.run(
            "coordination",
            "google-join",
            "--device",
            viewer.name,
            stdin=wrong,
            ok=False,
        )
        check(
            "error" in refused and not viewer.state()["attached"],
            "An incorrect decryption key registered the viewer",
        )
        for device in (travel, viewer):
            joined = device.run(
                "coordination", "google-join", "--device", device.name, stdin=code
            )
            check(
                joined["transport"] == "google"
                and joined["role"] == "viewer"
                and "pairing_code" not in joined,
                "Joining must attach the device as a viewer and keep its key private",
            )
        groups = [
            device.run("coordination", "profile")["group_fingerprint"]
            for device in profiles
        ]
        check(
            all(isinstance(group, str) and len(group) == 64 for group in groups)
            and len(set(groups)) == 1,
            "Enrolled computers could not verify the same Google group without revealing its key",
        )
        refused = viewer.run("coordination", "google-pair-code", ok=False)
        check(
            "error" in refused and code not in json.dumps(refused),
            "A viewer could reveal the group key",
        )
        del code
        check(
            documents()["files_created"] == 1 and not audit()["writes"],
            "Pairing created duplicate documents or wrote a calendar",
        )
        step(
            "Pair Home, Travel and a viewer through one private Google Doc",
            home,
            wrong_key_rejected=True,
            viewer_reveal_rejected=True,
            detail="Each profile signed in separately. Home created the document. The two other profiles supplied a pairing code through standard input.",
        )
    else:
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
    if google:
        before_ambiguous = documents()
        check(
            not travel.state()["enrolled"],
            "Expected an unregistered standby before testing the lost update",
        )
        server.documents.lose_reply_for = home.name
    home.run("coordination", "enroll", "travel")
    if google:
        recovered = documents()
        check(
            travel.state()["enrolled"] and len(recovered["lost_responses"]) == 1,
            "The committed enrollment was not recovered",
        )
        check(
            recovered["documents"][0]["revision"]
            == before_ambiguous["documents"][0]["revision"] + 1,
            "Recovery repeated a committed document update",
        )
        step(
            "Read back a Google Doc revision after the server loses its reply",
            travel,
            document_receipt=recovered["lost_responses"][0],
            detail="The document service committed standby enrollment and dropped its reply. Travel read back its enrollment after exactly one document change.",
        )
    home.run("migration", "leave", "--confirm")
    travel.run("coordination", "pull")
    # Warm classification separately on the two worker profiles. These requests only read calendars.
    travel.run("preview")
    for device in (home, travel):
        check(
            len(device.run("route", "list")["routes"]) == len(directions),
            "Shared route import did not match",
        )
    if google:
        baseline = home.state()["generation"]
        server.documents.race_next_writes({"home", "travel"})
        with ThreadPoolExecutor(max_workers=2) as pool:
            contenders = [
                pool.submit(device.run, "coordination", "claim")
                for device in (home, travel)
            ]
            for job in contenders:
                job.result(timeout=40)
        election = [device.state() for device in (home, travel)]
        votes = documents()
        attempts = votes["contending_writes"]
        check(
            len(attempts) == 2 and len({a["required"] for a in attempts}) == 1,
            "Contenders did not submit the same observed revision",
        )
        revision = attempts[0]["required"]
        stale = [r for r in votes["stale_responses"] if r["required"] == revision]
        check(
            stale and {r["device"] for r in attempts} == {"home", "travel"},
            "The service did not reject a stale contender",
        )
        check(
            len({s["holder"] for s in election}) == 1
            and sum(s["role"] == "writer" for s in election) == 1
            and all(
                s["generation"] == baseline + 1 and s["conflict"] for s in election
            ),
            "Competing processes did not converge on one chosen author and one recorded conflict",
        )
        step(
            "Two computers request the same revision and one becomes writer",
            home,
            contested_revision=revision,
            refused=stale,
            detail="Home and Travel each submitted the same required document revision. Google rejected the stale update. Both computers then reported one writer and a pending owner choice.",
        )
        home.run("coordination", "handback", "home")
        before = documents()
        writes = audit()["writes"]
        server.documents.online = False
        try:
            home.run("sync", ok=False)
            travel.run("sync", ok=False)
            check(
                audit()["writes"] == writes,
                "A worker sent a calendar mutation during the Google Doc outage",
            )
        finally:
            server.documents.online = True
        outage = documents()["rejected_during_outage"]
        check(
            outage.get("home") and outage.get("travel"),
            "Both computers must encounter the document outage",
        )
        server.documents.visible = False
        try:
            missing = home.run(
                "coordination",
                "google-create",
                "--device",
                "home",
                "--lease-seconds",
                "9",
                ok=False,
            )
            check(
                "error" in missing,
                "Returning to a missing paired document incorrectly succeeded",
            )
            home.run("sync", ok=False)
        finally:
            server.documents.visible = True
        after = documents()
        check(
            after["documents"] == before["documents"]
            and after["files_created"] == 1
            and audit()["writes"] == writes,
            "A missing or offline Google document caused a second group or a calendar mutation",
        )
        step(
            "An offline or missing Google Doc holds both computers",
            home,
            refused_during_outage=outage,
            additional_writes=0,
            detail="Both workers reached the unavailable document service. Calendar logs recorded zero mutations. Repeating setup on the paired Home computer reused its binding after the original document became visible again.",
        )
    else:
        home.run("coordination", "claim")
    travel.run("sync")
    for device in (home, travel):
        settled = device.state()
        check(
            settled["holder"] == "home" and not settled["conflict"],
            "A standby poll reopened the settled owner choice",
        )
    check(viewer.state()["role"] == "viewer", "A new viewer could elect itself")
    step("Home is the sync computer; Travel is an enrolled standby", home)
    server.capture = fault_provider
    provider_label = {"google": "Google", "icloud": "iCloud", "outlook": "Outlook"}[
        fault_provider
    ]
    processes = []
    try:
        watch_log = root / "travel-watch.jsonl"
        with watch_log.open("w", encoding="utf-8") as output:
            watch = travel.start("watch", "--interval", "15", stdout=output)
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
        if committed["action"] != "create" or committed["device"] != "home":
            out, err = stop(worker)
            summary = [
                (w["device"], w["provider"], w["action"])
                for w in before_crash["writes"]
            ]
            raise AssertionError(
                f"Expected a committed Home create. Fixture writes={summary}. Home result={out or err}"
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
            lambda: viewer.state()["holder"] == "travel",
            "Standby did not take over automatically",
        )
        takeover_seconds = round(time.monotonic() - interrupted_at, 2)
        # Home already left a pending write. Only Travel's completed report proves
        # its watch is sleeping and can be stopped without interrupting a second send.
        finished_poll = until(
            lambda: completed_writer_poll(watch_log),
            "Travel did not finish its first writer poll",
        )
        check(
            not finished_poll["errors"]
            and len(finished_poll["synced"]) == len(routes)
            and any(row["pending_readback"] > 0 for row in finished_poll["synced"]),
            f"Takeover poll did not reconcile the available routes: {finished_poll}",
        )
        stop(watch)
        step(
            "Travel takes over automatically and checks the missing receipt",
            travel,
            takeover_seconds=takeover_seconds,
            lease_seconds=9,
            poll_seconds=15,
            completed_routes=len(finished_poll["synced"]),
        )
        full_poll_at = time.monotonic()
        travel_generation = travel.state()["generation"]
        for _ in range(repeat):
            if time.monotonic() >= full_poll_at:
                blocked = travel.run("sync")
                full_poll_at = time.monotonic() + 2
            else:
                pending_route = next(
                    row["route_id"]
                    for row in finished_poll["synced"]
                    if row.get("pending_readback")
                )
                blocked = travel.run("sync", pending_route)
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
        recovery = travel.run("sync")
        check(not recovery["errors"], f"Recovery reported route errors: {recovery}")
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
            f"Positive provider readback did not settle the missing receipt: {recovery}",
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
        focus = next(
            e
            for e in owned(result)["outlook"]
            if e["data"]["start"]["dateTime"].startswith(instant(15)[:-1])
        )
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
        first = home.run("sync")
        check(
            sum(item.get("withheld", 0) for item in first["synced"]) == 2,
            "A single absent listing must not retire mirrors.",
        )
        with closing(sqlite3.connect(home.profile / "state.sqlite")) as db, db:
            changed = db.execute(
                "UPDATE source_proofs SET missing_since=missing_since-61 WHERE missing_since IS NOT NULL"
            )
            check(
                changed.rowcount == 2,
                "Two independent cancellation proofs were expected.",
            )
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
        evidence = {}
        if google:
            evidence = documents()
            check(
                evidence["privacy_failures"] == 0
                and evidence["envelopes_with_distinct_nonces"]
                == sum(evidence["applied_by_device"].values()),
                "The wire history exposed event or key material, or reused a document nonce",
            )
            check(
                evidence["documents"][0]["revision"]
                == 1 + sum(evidence["applied_by_device"].values()),
                "Document revision accounting did not match its independent write log",
            )
        return {
            "date": DAY,
            "test_calendar_service": "Loopback Google, Outlook and CalDAV HTTP fixtures",
            "workers": "Separate Rust CLI processes and private profiles on one computer",
            "approval": "Disposable calendars only",
            "coordination_transport": transport,
            "google_coordination": evidence if google else None,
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
    parser.add_argument("--transport", choices=("local", "google"), default="local")
    parser.add_argument(
        "--profiles",
        type=Path,
        help="Retain the invented profiles in this empty directory",
    )
    parser.add_argument(
        "--capture-desktop",
        type=Path,
        help="Capture the connected Home window with a desktop app installed beside this disposable CLI",
    )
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
        with ExitStack() as stack:
            if args.profiles:
                root = args.profiles.resolve()
                root.mkdir(parents=True, exist_ok=True)
                check(
                    not any(root.iterdir()),
                    "Choose an empty directory for disposable profiles",
                )
            else:
                root = Path(
                    stack.enter_context(
                        tempfile.TemporaryDirectory(prefix="calendar-device-proof-")
                    )
                )
            result = run(
                args.binary.resolve(),
                root,
                server,
                args.retries,
                args.interrupt_provider,
                args.transport,
            )
            if args.capture_desktop:
                desktop = args.capture_desktop.resolve()
                binary = args.binary.resolve()
                check(
                    desktop.with_name(binary.name).samefile(binary),
                    "Install this desktop app beside the same disposable CLI",
                )
                screenshot = args.report.with_name(args.report.stem + "-home.png")
                subprocess.run(
                    [
                        str(desktop),
                        "--data-dir",
                        str(root / "home"),
                        "--view",
                        "devices",
                        "--screenshot",
                        str(screenshot),
                    ],
                    env=dict(
                        os.environ,
                        SCS_DISPOSABLE_PORT=str(server.server_port),
                        SCS_DISPOSABLE_WORKER="home",
                    ),
                    check=True,
                    timeout=125,
                )
                result["desktop_screenshot"] = screenshot.name
            args.report.write_text(
                json.dumps(result, indent=2) + "\n", encoding="utf-8"
            )
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
