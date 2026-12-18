"""Rehearse a managed Busy-only migration and retirement on invented loopback calendars."""

import argparse
import hashlib
import json
import re
import sqlite3
import subprocess
import tempfile
import threading
from collections import Counter
from contextlib import closing
from copy import deepcopy
from datetime import UTC, datetime
from pathlib import Path

from calendars import cloud_event
from migration_coverage import (
    LocalCLI,
    Scenario,
    check,
    compare,
    review,
    stamp,
    summarize,
)

LEGACY_STOPPED = ("lost", "moved", "removed")
# The independent workshop already occupies "lost".
GAPS = ("moved", "removed")
MOVED_ID = "moved-physical-replacement"


def instant(value):
    t = datetime.fromisoformat(value["dateTime"])
    if t.tzinfo is None:
        check(value.get("timeZone") == "UTC", "Unqualified fixture event time.")
        t = t.replace(tzinfo=UTC)
    return t.astimezone(UTC)


def span(event):
    return instant(event["start"]), instant(event["end"])


def id_digest(ids):
    return hashlib.sha256(json.dumps(sorted(ids)).encode()).hexdigest()[:16]


def events(audit, kind):
    return {event["id"]: event["data"] for event in audit["events"][kind]}


def watch(service, sources, foreign, keys, expected_owned, cover=True):
    """Verify full fixture records and count exact in-span coverage for each original."""
    audit = service.audit()
    check(events(audit, "google") == sources, "An original was changed by the CLI.")
    check(not events(audit, "icloud"), "An inactive calendar was changed.")
    foreign_now = {}
    by_key = {}
    for record in audit["events"]["outlook"]:
        data = record["data"]
        check(data["id"] == record["id"], "Destination provider ID changed.")
        if record["key"] is None:
            foreign_now[record["id"]] = data
        else:
            check(record["key"] not in by_key, "Duplicate owned key on the provider.")
            check(
                data["subject"] == "Busy" and data.get("showAs") == "busy",
                "A block exposed source text or failed to reserve time.",
            )
            by_key[record["key"]] = data
    check(foreign_now == foreign, "A foreign block or independent invitation changed.")
    check(
        set(by_key) == {keys[name] for name in expected_owned},
        "Unexpected owned mirrors.",
    )
    if cover:
        for native_id, src in sources.items():
            name = "moved" if native_id == MOVED_ID else native_id
            exact = [
                item
                for item in (
                    foreign_now.get("legacy-" + name)
                    or (foreign_now.get("independent") if name == "lost" else None),
                    by_key.get(keys.get(name)),
                )
                if item is not None and span(item) == span(src)
            ]
            check(
                len(exact) == 1, f"Expected exactly one availability block for {name}."
            )
    check(
        all(
            w["provider"] == "outlook"
            and w["key"] in keys.values()
            and w["id"] not in foreign
            for w in audit["writes"]
        ),
        "A provider accepted an unauthorized mutation.",
    )
    check(
        [(r["provider"], r["method"]) for r in audit["mutation_requests"]]
        == [(w["provider"], w["method"]) for w in audit["writes"]],
        "An unexpected calendar mutation was attempted.",
    )
    return {name: by_key[keys[name]]["id"] for name in expected_owned}


def changes_since(service, checkpoint, method, ids):
    changes = service.audit()["writes"][checkpoint:]
    check(
        len(changes) == len(ids)
        and {w["id"] for w in changes} == set(ids)
        and all(w["provider"] == "outlook" and w["method"] == method for w in changes),
        f"Unexpected {method} write count or identity.",
    )
    return len(changes)


def sync(cli, all_routes=False):
    report = cli.run("sync", *([] if all_routes else [cli.route]))
    check(
        not report["errors"]
        and [r["route_id"] for r in report["synced"]] == [cli.route],
        "Expected only the approved direction to reconcile successfully.",
    )
    return report["synced"][0]


def confirm_previous_coverage(cli, service):
    refs = review(cli, service)
    with service.lock:
        old = cloud_event("outlook", "legacy-removed", "Busy", stamp(18), stamp(19))
        old["bodyPreview"] = (
            "Availability block https://calendar.notion.so/calendar/example"
        )
        control = cloud_event(
            "outlook", "inactive-control", "Independent rehearsal", stamp(22), stamp(23)
        )
        control["attendees"] = [{"emailAddress": {"address": "reader@fixture.invalid"}}]
        for event in (old, control):
            service.records["outlook"][event["id"]] = event
    rows = {r["id"]: r for r in cli.run("migration", "review", cli.route)["rows"]}
    for role in ("possible", "removed"):
        (candidate,) = [
            c for c in rows[refs[role]]["candidates"] if c["kind"] == "possible_notion"
        ]
        cli.run("migration", "confirm", candidate["id"])
    reviewed = cli.run("migration", "review", cli.route)["rows"]
    check(
        len(reviewed) == 6 and all(r["state"] == "confirmed_legacy" for r in reviewed),
        "The owner did not confirm all six starting blocks.",
    )
    return refs


def verify_reverse(cli, reverse, prior_source):
    reviewed = cli.run("migration", "review", reverse)["rows"]
    (orphan,) = [
        r
        for r in reviewed
        if r["title"] == "Busy"
        and datetime.fromisoformat(r["start"]) == span(prior_source["sibling"])[0]
    ]
    (control,) = [r for r in reviewed if r["title"] == "Independent rehearsal"]
    check(
        orphan["state"] == "upstream_copy",
        "A confirmed legacy copy could echo as a new original.",
    )
    preview = cli.run("preview", reverse)
    rows = {r["source_ref"]: r for r in preview["rows"]}
    check(
        preview["enabled"] is False
        and preview["held_for_migration"] >= 1
        and orphan["id"] not in rows
        and rows[control["id"]]["action"] == "create"
        and rows[control["id"]]["title"] == "Busy",
        "The disabled reverse preview did not distinguish a protected copy from an independent source.",
    )


def interrupted_move(cli, service, previous_id):
    """Commit a provider PATCH, stop its CLI before the response, then recover by exact readback."""
    checkpoint = len(service.history)
    with service.lock:
        service.capture = "outlook"
        service.committed.clear()
        service.release_response.clear()
    worker = subprocess.Popen(
        [*cli.cmd, "sync", cli.route],
        env=cli.env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        check(
            service.committed.wait(45), "Provider never committed the recurring move."
        )
        changes_since(service, checkpoint, "PATCH", [previous_id])
    finally:
        if worker.poll() is None:
            worker.terminate()
        try:
            worker.communicate(timeout=8)
        except subprocess.TimeoutExpired:
            worker.kill()
            worker.communicate(timeout=8)
        finally:
            service.release_response.set()
    interrupted = cli.run("coordination", "status")
    check(
        interrupted["pending"] == interrupted["in_flight"] == 1,
        "Lost response did not leave an issued durable operation.",
    )
    sync(cli)
    recovered = cli.run("coordination", "status")
    check(
        recovered["pending"] == recovered["in_flight"] == 0,
        "The moved event was not recovered by provider readback.",
    )
    patches = changes_since(service, checkpoint, "PATCH", [previous_id])
    return {
        "in_flight_after_interruption": interrupted["in_flight"],
        "in_flight_after_readback": recovered["in_flight"],
        "accepted_patches": patches,
    }


def exercise(binary, profile, service):
    cli = LocalCLI(binary, profile, service)
    refs = confirm_previous_coverage(cli, service)
    keys = {}
    reverse = cli.run(
        "route",
        "add",
        "--from",
        "outlook/office",
        "--to",
        "google/studio",
        "--policy",
        "busy",
    )["id"]
    before_src = deepcopy(service.records["google"])
    before_dest = deepcopy(service.records["outlook"])
    watch(service, before_src, before_dest, keys, [])
    recorded = cli.run("migration", "baseline", cli.route, "--days", "14")
    saved = recorded["baseline"]
    check(
        recorded["route_id"] == cli.route
        and recorded["sample"] is False
        and recorded["provider_writes"] == 0
        and saved["occurrence_count"] == len(before_src),
        "The saved rollback baseline must include all six confirmed originals.",
    )
    sources = deepcopy(before_src)
    foreign = deepcopy(before_dest)
    with service.lock:
        # The separate legacy service stops maintaining these three blocks. A fourth
        # original is canceled while its old foreign copy remains in the destination.
        for name in LEGACY_STOPPED:
            del service.records["outlook"]["legacy-" + name], foreign["legacy-" + name]
        del service.records["google"]["sibling"], sources["sibling"]
    verify_reverse(cli, reverse, before_src)
    cli.run("migration", "leave", "--single-computer", "cutover-worker", "--confirm")
    create = cli.run("preview", cli.route)
    check(
        create["enabled"] is False
        and len(create["rows"]) == len(GAPS)
        and {r["source_ref"] for r in create["rows"]} == {refs[name] for name in GAPS}
        and all(
            r["action"] == "create" and r["title"] == "Busy" for r in create["rows"]
        ),
        "Busy-only preview proposed a covered original or omitted a gap.",
    )
    check(
        not service.mutation_requests, "Preparing the cutover issued a provider write."
    )
    enabled = cli.run("enable", cli.route, "--approval", create["approval"])
    check(
        enabled["enabled"] and enabled["reviewed"] and enabled["policy"] == "busy",
        "Only the owner-approved Busy route may enter managed sync.",
    )
    sync(cli, all_routes=True)
    # Freeze the issued, destination-specific keys by unique provider interval.
    # A reader who only knows a source reference must not reconstruct a key.
    for name in GAPS:
        issued = [
            row["key"]
            for row in service.audit()["events"]["outlook"]
            if row["key"] and span(row["data"]) == span(sources[name])
        ]
        check(
            len(issued) == 1
            and re.fullmatch(r"scs2-[a-f0-9]{24}-[a-f0-9]{32}", issued[0])
            and cli.route not in issued[0]
            and refs[name] not in issued[0],
            "Missing or correlatable destination key.",
        )
        keys[name] = issued[0]
    ids = watch(service, sources, foreign, keys, GAPS)
    created = changes_since(service, 0, "POST", ids.values())
    after_cutover = len(sources)
    check(
        len(set(ids.values())) == len(GAPS),
        "Distinct occurrences shared a physical destination.",
    )
    idle_checkpoint = len(service.history)
    sync(cli, all_routes=True)
    check(
        watch(service, sources, foreign, keys, GAPS) == ids,
        "An unchanged pass recreated a mirror.",
    )
    changes_since(service, idle_checkpoint, "POST", [])

    moved = sources.pop("moved")
    moved.update(
        id=MOVED_ID,
        start={"dateTime": stamp(15), "timeZone": "UTC"},
        end={"dateTime": stamp(16), "timeZone": "UTC"},
        etag='"2"',
    )
    sources[MOVED_ID] = moved
    with service.lock:
        del service.records["google"]["moved"]
        service.records["google"][MOVED_ID] = deepcopy(moved)
    recovery = interrupted_move(cli, service, ids["moved"])
    check(
        watch(service, sources, foreign, keys, GAPS) == ids,
        "Moving a recurrence changed its owned destination identity.",
    )
    with service.lock:
        del sources["removed"], service.records["google"]["removed"]
    checkpoint = len(service.history)
    sync(cli)
    changes_since(service, checkpoint, "DELETE", [])
    # A single absent listing must not authorize a retirement.
    with closing(sqlite3.connect(profile / "state.sqlite")) as database, database:
        changed = database.execute(
            "UPDATE source_proofs SET missing_since=missing_since-61 WHERE route=? AND key=? AND missing_since IS NOT NULL",
            (cli.route, keys["removed"]),
        )
        check(changed.rowcount == 1, "The first missing observation did not persist.")
    sync(cli)
    cancelled = changes_since(service, checkpoint, "DELETE", [ids["removed"]])
    remaining = {name: ids[name] for name in ("moved",)}
    check(
        watch(service, sources, foreign, keys, remaining) == remaining,
        "Canceling one original changed another copy.",
    )
    checkpoint = len(service.history)
    sync(cli, all_routes=True)
    changes_since(service, checkpoint, "DELETE", [])
    cli.run("route", "remove", cli.route, "--confirm", failure=True)
    cli.run("pause", cli.route)
    # Clap can reject missing confirmation before JSON output is configured.
    refusal = subprocess.run(
        [*cli.cmd, "route", "remove", cli.route, "--keep-route"],
        env=cli.env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    check(
        refusal.returncode != 0
        and not refusal.stdout.strip()
        and "--confirm" in refusal.stderr
        and len(service.mutation_requests) == checkpoint,
        "Keeping the baseline must require confirmation before retiring any block.",
    )
    checkpoint = len(service.history)
    plan = cli.run("route", "remove", cli.route, "--dry-run")
    planned = plan["would_remove"]
    check(
        plan["dry_run"] is True
        and plan["provider_writes"] == 0
        and plan["route_id"] == cli.route
        and plan["count"] == len(planned) == len(remaining)
        and {(r["key"], r["id"]) for r in planned}
        == {(keys[name], native_id) for name, native_id in remaining.items()}
        and all(r["title"] == "Busy" and r["verification"] for r in planned),
        "Retirement preview did not list precisely the independently witnessed owned blocks.",
    )
    for row in planned:
        remote = events(service.audit(), "outlook")[row["id"]]
        check(
            (datetime.fromisoformat(row["start"]), datetime.fromisoformat(row["end"]))
            == span(remote),
            "Retirement preview reported a stale provider interval.",
        )
    watch(service, sources, foreign, keys, remaining)
    changes_since(service, checkpoint, "DELETE", [])
    prior_approval = cli.run("preview", cli.route)["approval"]
    cli.run("route", "remove", cli.route, "--confirm", "--keep-route")
    retired = changes_since(service, checkpoint, "DELETE", remaining.values())
    watch(service, sources, foreign, keys, [], cover=False)
    cli.run("enable", cli.route, "--approval", prior_approval, failure=True)
    # Only the simulated legacy service reinstates its own copies. The two
    # independent invitations and every retained foreign object stay in place.
    with service.lock:
        del service.records["google"][MOVED_ID]
        for name in ("moved", "removed", "sibling"):
            service.records["google"][name] = deepcopy(before_src[name])
        for name in LEGACY_STOPPED:
            key = "legacy-" + name
            service.records["outlook"][key] = deepcopy(before_dest[key])
    cli.run("migration", "observe")
    paused = cli.run("sync")
    status = cli.run("status")
    remote = cli.run("coordination", "status")
    check(
        paused["observation"] is True
        and paused["synced"] == []
        and paused["errors"] == []
        and status["migration"]["observation"]
        and remote["observing"]
        and remote["holder"] is None
        and remote["pending"] == remote["in_flight"] == 0
        and {r["id"] for r in status["routes"]} == {cli.route, reverse}
        and all(not r["enabled"] and not r["reviewed"] for r in status["routes"]),
        "Returning to observation left an active route, writer or operation.",
    )
    before_compare = len(service.mutation_requests)
    comparison, _ = compare(cli, service)
    check(
        comparison["baseline"] == saved and comparison["provider_writes"] == 0,
        "Rollback comparison lost or replaced the owner's original baseline.",
    )
    restored_states = {}
    for role in refs:
        state = ("confirmed_legacy", 1, 0, int(role == "lost"))
        restored_states[role] = ("unchanged", state, state)
    unchanged = summarize(comparison, refs, restored_states)["counts"]
    check(
        len(service.mutation_requests) == before_compare,
        "Comparing the retained baseline wrote to a provider.",
    )
    watch(service, before_src, before_dest, keys, [])
    changes_since(service, checkpoint, "DELETE", remaining.values())
    restored_dest = events(service.audit(), "outlook")
    return {
        "fixture": "invented loopback Google and Outlook calendars",
        "policy": "Busy only",
        "confirmed_initial_coverage": len(before_src),
        "foreign_destination_records_verified_in_full": len(before_dest),
        "retained_foreign_records_during_cutover": len(foreign),
        "foreign_destination_id_digests": {
            "before": id_digest(before_dest),
            "restored": id_digest(restored_dest),
        },
        "independent_invitations_unchanged": sum(
            bool(e.get("attendees")) for e in restored_dest.values()
        ),
        "verified_gaps_filled": created,
        "exactly_one_block_per_remaining_original": {
            "after_cutover": after_cutover,
            "after_move": after_cutover,
            "after_cancellation": len(sources),
            "restored": len(before_src),
        },
        "owned_destination_id_digests": {
            name: id_digest([i]) for name, i in ids.items()
        },
        "recurrence_preserved_destination_id": True,
        "uncertain_move": recovery,
        "cancellation_deletes": cancelled,
        "disabled_reverse_preview_excluded_confirmed_orphan": True,
        "disabled_reverse_preview_proposed_independent_control": True,
        "retirement": {
            "previewed": len(planned),
            "preview_provider_writes": plan["provider_writes"],
            "deleted": retired,
            "missing_confirmation_rejected": True,
            "previous_preview_approval_rejected": True,
        },
        "rollback_baseline": {
            "saved_occurrences": saved["occurrence_count"],
            "original_metadata_preserved": comparison["baseline"] == saved,
            "comparison": unchanged,
            "confirmed_legacy_unchanged": sum(
                r["after"]["state"] == "confirmed_legacy" for r in comparison["changes"]
            ),
            "independent_events_recognized": sum(
                r["after"]["independent_events"] for r in comparison["changes"]
            ),
            "provider_mutation_requests": len(service.mutation_requests)
            - before_compare,
        },
        "calendar_mutation_requests": len(service.mutation_requests),
        "accepted_methods": dict(Counter(w["method"] for w in service.history)),
        "accepted_writes_by_provider": {
            p: sum(w["provider"] == p for w in service.history)
            for p in ("google", "outlook", "icloud")
        },
        "restored_original_and_foreign_records_match_in_full": True,
        "final_observation": {
            "local": status["migration"]["observation"],
            "shared": remote["observing"],
            "holder": remote["holder"],
            "pending": remote["pending"],
            "in_flight": remote["in_flight"],
            "enabled_routes": sum(r["enabled"] for r in status["routes"]),
            "disabled_routes": sum(not r["enabled"] for r in status["routes"]),
        },
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        required=True,
        help="CLI built with --features disposable-providers",
    )
    parser.add_argument(
        "--report",
        type=Path,
        default=Path(__file__).resolve().parents[2]
        / "dist/migration-comparison/managed-cutover.json",
    )
    args = parser.parse_args()
    with Scenario() as service:
        thread = threading.Thread(target=service.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="migration-managed-") as directory:
                receipt = exercise(
                    args.binary.resolve(strict=True), Path(directory), service
                )
        finally:
            service.release_response.set()
            service.shutdown()
            thread.join(timeout=5)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", encoding="utf-8", dir=args.report.parent, delete=False
    ) as output:
        json.dump(receipt, output, indent=2)
        output.write("\n")
    Path(output.name).replace(args.report)
    print(f"Managed migration and retirement passed. Receipt: {args.report}")


if __name__ == "__main__":
    main()
