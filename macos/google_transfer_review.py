"""Inspect and conditionally trash a reviewed set of secondary copies during handover.

Never called by the login worker. The digest binds a destination, IDs, versions
and exact times. Use a separate provider read to construct the approval.
"""

import argparse
import fcntl
import hashlib
import json
import logging
import os
import time
from zoneinfo import ZoneInfo

import google_direction as g
import google_mesh as mesh


def fingerprint(email, rows, zone):
    lines = sorted(
        json.dumps([eid, item["etag"], *g.period(item, zone)], separators=(",", ":"))
        for eid, item in rows.items()
    )
    return hashlib.sha256(("\n".join([email, *lines]) + "\n").encode()).hexdigest()


def approved_copies(rows, config, zone, now, before, states, count, digest):
    dest = config["emails"][1]
    saved = mesh.ROOT / "prior-series.json"
    series = mesh.load(saved)[1] if saved.exists() else {}
    selected = mesh.return_copies(rows, config, zone, now, before, states, 1, series)
    g.check(
        0 < count == len(selected) <= 100
        and fingerprint(dest, selected, zone) == digest,
        "copy list or version changed",
    )
    holds = {tuple(r["span"]) for r in states[0]["owned"].values()}
    originals = [
        g.period(x, zone)
        for eid, x in rows.items()
        if not g.placeholder(x)
        and g.opaque(x)
        and before.get(mesh.token(config, 1, eid)) == [*g.period(x, zone), False, True]
    ]
    for x in selected.values():
        a, b = g.period(x, zone)
        g.check(
            now < a
            and (a, b) in holds
            and any(lo <= a and b <= hi for lo, hi in originals)
            and x["etag"]
            and x["status"] == "confirmed"
            and x["creator"]["email"] == x["organizer"]["email"] == dest
            and x.get("summary") == "Busy"
            and x.get("eventType", "default") == "default"
            and "source=blockedEvent" in x.get("description", "")
            and g.TAG not in x.get("extendedProperties", {}).get("private", {})
            and not any(
                x.get(k)
                for k in (
                    "location",
                    "attendees",
                    "attendeesOmitted",
                    "attachments",
                    "conferenceData",
                    "recurrence",
                    "recurringEventId",
                    "locked",
                )
            ),
            "unverified, changed or uncovered copy",
        )
    return selected


def versions(rows):
    return {eid: row["etag"] for eid, row in rows.items()}


def trash(service, selected, rows, busy, zone, lo, hi):
    expected = versions(rows)
    ids = sorted(selected)
    for start in range(0, len(ids), 10):
        # Each chunk is bounded by an independent check of all original versions.
        current, coverage = g.read_calendar(service, lo, hi, zone)
        g.check(versions(current) == expected and busy == coverage, "calendar changed")
        for eid in ids[start : start + 10]:
            req = service.events().delete(
                calendarId="primary", eventId=eid, sendUpdates="none"
            )
            req.headers["If-Match"] = selected[eid]["etag"]
            req.execute(num_retries=0)
            expected.pop(eid)
    final, coverage = g.read_calendar(service, lo, hi, zone)
    g.check(versions(final) == expected and busy == coverage, "check cleanup result")


def run(args, now):
    config = mesh.load(mesh.CONFIG)
    g.check(config["stage"] == 1 and not config["paused"], "wrong stage")
    zone = ZoneInfo(config["zone"])
    before = mesh.load(mesh.BEFORE)
    states = [mesh.load(mesh.ledger(i)) for i in range(3)]
    g.check(
        all(not x.get("pending") and not x.get("batch") for x in states),
        "unsettled write",
    )
    g.workspace()
    services = [
        g.api(account, args.trash and i == 1, zone)
        for i, account in enumerate(config["emails"])
    ]
    view = mesh.read_window(services, zone, now)
    report = mesh.audit(view, config, zone, now, before, states)
    g.check(
        all(
            not any(
                report[label][k]
                for k in (
                    "missing",
                    "lost_minutes",
                    "owned_overlap_seconds",
                    "originals_lost",
                )
            )
            for label in mesh.LABELS
        )
        and report["protected"]["count"] == report["protected"]["covered_once"],
        "transfer coverage needs review",
    )
    selected = approved_copies(
        view[1][0], config, zone, now, before[1], states, args.count, args.review
    )
    spans = [g.period(x, zone) for x in selected.values()]
    lo, hi = min(s[0] for s in spans), max(s[1] for s in spans)
    rows, busy = g.read_calendar(services[1], lo, hi, zone)
    # Read complete endpoints, including the tail beyond the rolling cutoff.
    expected = {
        k: v
        for k, v in view[1][0].items()
        if g.period(v, zone)[0] < hi and g.period(v, zone)[1] > lo
    }
    g.check(versions(expected) == versions(rows), "affected times changed")
    if args.trash:
        trash(services[1], selected, rows, busy, zone, lo, hi)
    return {
        "verified": len(selected),
        "trashed": len(selected) if args.trash else 0,
        "busy_intervals": len(busy),
        "unchanged_others": len(rows) - len(selected),
    }


def main():
    from google.auth.exceptions import GoogleAuthError
    from googleapiclient.errors import Error as GoogleAPIError

    parser = argparse.ArgumentParser()
    parser.add_argument("--count", type=int, required=True)
    parser.add_argument("--review", required=True)
    parser.add_argument("--trash", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    logging.disable(logging.CRITICAL)
    g.private(mesh.ROOT)
    with (mesh.ROOT / "run.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            result = run(args, int(time.time()))
        except (
            g.Halt,
            OSError,
            GoogleAuthError,
            GoogleAPIError,
            ValueError,
            KeyError,
        ) as exc:
            print(
                json.dumps(
                    {
                        "error": str(exc)
                        if isinstance(exc, g.Halt)
                        else type(exc).__name__,
                        "http": getattr(exc, "status_code", None),
                    }
                )
            )
            return 1
        print(json.dumps(result))
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
