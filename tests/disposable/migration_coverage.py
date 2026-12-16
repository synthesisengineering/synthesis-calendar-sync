"""Exercise read-only migration review, baseline and comparison against localhost provider adapters."""

import argparse
import hashlib
import json
import os
import sqlite3
import subprocess
import tempfile
import threading
from collections import Counter
from contextlib import closing
from copy import deepcopy
from datetime import UTC, datetime, timedelta
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

from calendars import DAY, Calendars, Handler, cloud_event

WINDOWS = {
    "google": "/google/calendars/studio/events",
    "outlook": "/outlook/me/calendars/office/calendarView",
}
CHANGES = ("unchanged", "added", "removed", "moved", "coverage_changed")
COUNTS = ("matched_blocks", "possible_blocks", "independent_events")


def check(value, message):
    if not value:
        raise AssertionError(message)


def stamp(hour, day=0):
    return (
        datetime.fromisoformat(DAY).replace(tzinfo=UTC, hour=hour) + timedelta(days=day)
    ).isoformat()


class AuditHandler(Handler):
    def handle_api(self):
        with self.server.lock:
            self.server.methods[self.command] += 1
        super().handle_api()

    def reply(self, status, *args, **kwargs):
        url = urlsplit(self.path)
        if self.command == "GET" and url.path in WINDOWS.values():
            query = parse_qs(url.query)
            provider = "google" if url.path == WINDOWS["google"] else "outlook"
            keys = (
                ("timeMin", "timeMax")
                if provider == "google"
                else ("startDateTime", "endDateTime")
            )
            window = tuple(
                datetime.fromisoformat(query[k][0]).astimezone(UTC) for k in keys
            )
            with self.server.lock:
                self.server.reads.append((provider, status, window))
        return super().reply(status, *args, **kwargs)

    def cloud(self, kind, method, path, query, body):
        status, payload, mime, tag = super().cloud(kind, method, path, query, body)
        if (
            method == "GET"
            and self.server.fail_page == kind
            and urlsplit(self.path).path == WINDOWS[kind]
        ):
            token = "pageToken" if kind == "google" else "$skiptoken"
            if token in query:
                return 503, {"error": "Invented page unavailable"}, mime, tag
            field = "items" if kind == "google" else "value"
            payload = {field: payload[field][:1]}
            if kind == "google":
                payload["nextPageToken"] = "fixture-second-page"
            else:
                next_query = {**query, token: ["fixture-second-page"]}
                payload["@odata.nextLink"] = (
                    self.server.root
                    + WINDOWS[kind]
                    + "?"
                    + urlencode(next_query, doseq=True)
                )
        return status, payload, mime, tag


class Scenario(Calendars):
    def __init__(self):
        super().__init__(handler=AuditHandler)
        self.reads = []
        self.methods = Counter()
        self.fail_page = None
        src, dest = {}, {}
        self.records.update(google=src, outlook=dest, icloud={})
        specs = [
            ("survivor", 9, 0),
            ("lost", 11, 0),
            ("moved", 13, 0),
            ("sibling", 13, 1),
            ("possible", 7, 0),
            ("removed", 18, 0),
        ]
        for name, hour, day in specs:
            series = name in ("moved", "sibling")
            src[name] = cloud_event(
                "google",
                name,
                "Studio series" if series else "Invented " + name,
                stamp(hour, day),
                stamp(hour + 1, day),
            )
            if series:
                src[name].update(
                    recurringEventId="studio-series",
                    iCalUID="series@fixture.invalid",
                    originalStartTime={"dateTime": stamp(hour, day)},
                )
            if name != "removed":
                key = "legacy-" + name
                dest[key] = cloud_event(
                    "outlook", key, "Busy", stamp(hour, day), stamp(hour + 1, day)
                )
                dest[key]["bodyPreview"] = (
                    "Availability block https://calendar.notion.so/calendar/example"
                )
        invite = cloud_event(
            "outlook",
            "independent",
            "Independent workshop invitation",
            stamp(11),
            stamp(12),
        )
        invite["attendees"] = [{"emailAddress": {"address": "guest@fixture.invalid"}}]
        dest[invite["id"]] = invite
        self.initial_source = deepcopy(src)
        self.initial_destination = deepcopy(dest)

    def pause_simulation(self):
        # This models the separate legacy service and a person editing the original.
        # It bypasses HTTP, keeping all calendar requests from the CLI independently visible.
        with self.lock:
            dest, src = self.records["outlook"], self.records["google"]
            del dest["legacy-lost"]
            moved = src.pop("moved")
            moved.update(
                id="moved-physical-replacement",
                start={"dateTime": stamp(15), "timeZone": "UTC"},
                end={"dateTime": stamp(16), "timeZone": "UTC"},
                etag='"2"',
            )
            src[moved["id"]] = moved
            del src["removed"]
            src["added"] = cloud_event(
                "google", "added", "Invented added", stamp(21), stamp(22)
            )

    def restore(self):
        with self.lock:
            dest, src = self.records["outlook"], self.records["google"]
            dest["legacy-lost"] = deepcopy(self.initial_destination["legacy-lost"])
            del src["moved-physical-replacement"], src["added"]
            for name in ("moved", "removed"):
                src[name] = deepcopy(self.initial_source[name])

    def destination_witness(self, missing=()):
        audit = self.audit()
        observed = {event["id"]: event["data"] for event in audit["events"]["outlook"]}
        expected = {
            k: v for k, v in self.initial_destination.items() if k not in missing
        }
        check(
            observed == expected
            and all(key == evt["id"] for key, evt in observed.items()),
            "A destination identity, interval, attendee or provider field changed unexpectedly.",
        )
        check(
            not audit["mutation_requests"]
            and not audit["writes"]
            and set(self.methods) <= {"GET"},
            "The CLI issued a calendar mutation request.",
        )
        return {
            key: hashlib.sha256(key.encode()).hexdigest()[:16]
            for key in sorted(observed)
        }


class LocalCLI:
    def __init__(self, binary, profile, service):
        self.cmd = [str(binary), "--json", "--data-dir", str(profile)]
        self.env = {
            **os.environ,
            "SCS_DISPOSABLE_PORT": str(service.server_port),
            "SCS_DISPOSABLE_WORKER": "review",
        }
        status = self.run("status")
        check(
            status.get("build_mode") == "disposable"
            and status.get("disposable_providers") is True
            and status.get("disposable_calendars") is True
            and status["accounts"] == []
            and status["routes"] == [],
            "This rehearsal requires a fresh profile and the fully disposable build.",
        )
        with closing(sqlite3.connect(profile / "state.sqlite")) as db:
            for kind in ("google", "outlook"):
                db.execute(
                    "INSERT INTO accounts(id,value) VALUES(?,?)",
                    (kind, json.dumps({"id": kind, "provider": kind})),
                )
            db.commit()
        self.route = self.run(
            "route",
            "add",
            "--from",
            "google/studio",
            "--to",
            "outlook/office",
            "--policy",
            "busy",
        )["id"]
        self.observing()

    def run(self, *args, failure=False):
        result = subprocess.run(
            [*self.cmd, *args],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        if failure:
            check(
                result.returncode != 0 and not result.stdout.strip(),
                "A failed read returned a migration report.",
            )
            error = json.loads(result.stderr)
            check(
                isinstance(error.get("error"), str)
                and not {"rows", "changes", "summary"}.intersection(error),
                "The CLI did not fail closed on an incomplete snapshot.",
            )
            return error
        check(
            result.returncode == 0,
            f"Fixture command {' '.join(args[:2])} failed: {result.stderr.strip()}",
        )
        return json.loads(result.stdout)

    def observing(self):
        status = self.run("status")
        check(
            status["migration"]["observation"]
            and len(status["routes"]) == 1
            and status["routes"][0]["id"] == self.route
            and status["routes"][0]["enabled"] is False
            and status["routes"][0]["reviewed"] is False
            and not status["coordination"]["attached"],
            "The observation profile armed a writer or changed its single disabled direction.",
        )


def review(cli, fixture):
    def rows():
        result = cli.run("migration", "review", cli.route, "--days", "14")
        check(
            result.get("sample") is False and result.get("mode") == "observation",
            "Expected a fresh provider review.",
        )
        return result["rows"]

    # Exercise the Google HTML decoder on an inbound copy alongside originals.
    # The disposable provider owns this fixture. The client only performs GETs.
    incoming = cloud_event("google", "returning", "Busy", stamp(4), stamp(5))
    incoming["description"] = (
        'Event blocked with <b><a href="https://www.notion.com/product/calendar?source=blockedEvent">'
        "Notion Calendar</a></b>."
    )
    with fixture.lock:
        fixture.records["google"]["returning"] = incoming
    try:
        (held,) = [r for r in rows() if r["state"] == "possible_notion_copy"]
        check(
            held["title"] == "Busy" and not held["candidates"],
            "A returning Google block was treated as an original.",
        )
    finally:
        with fixture.lock:
            del fixture.records["google"]["returning"]
    raw = rows()
    refs = {}
    for name, original in fixture.initial_source.items():
        (row,) = [
            r
            for r in raw
            if r["title"] == original["summary"]
            and datetime.fromisoformat(r["start"])
            == datetime.fromisoformat(original["start"]["dateTime"])
        ]
        refs[name] = row["id"]
        if name not in ("possible", "removed"):
            (block,) = [c for c in row["candidates"] if c["kind"] == "possible_notion"]
            cli.run("migration", "confirm", block["id"])
        if name == "lost":
            (invitation,) = [
                c
                for c in row["candidates"]
                if c["title"] == "Independent workshop invitation"
            ]
            cli.run("migration", "independent", invitation["id"])
    checked = {r["id"]: r for r in rows()}
    check(
        len(checked) == len(set(refs.values())) == 6,
        "Recurrence instances did not stay distinct.",
    )
    for role, ref in refs.items():
        desired = {"possible": "needs_review", "removed": "uncovered"}.get(
            role, "confirmed_legacy"
        )
        check(
            checked[ref]["state"] == desired,
            "The observation review reported the wrong coverage.",
        )
    (invite,) = [c for c in checked[refs["lost"]]["candidates"] if c["independent"]]
    check(
        invite["kind"] == "independent",
        "The coincident invitation was counted as a mirror.",
    )
    return refs


def compare(cli, fixture):
    start = len(fixture.reads)
    report = cli.run("migration", "compare", cli.route)
    check(
        report.get("sample") is False and report.get("simulated_unblock") is False,
        "Comparison used a built-in example in place of the HTTP providers.",
    )
    observed = fixture.reads[start:]
    check(
        [(p, s) for p, s, _ in observed] == [("google", 200), ("outlook", 200)],
        "Comparison did not read both actual provider windows.",
    )
    check(
        observed[0][2] == observed[1][2], "Providers used different comparison windows."
    )
    return report, observed[0][2]


def failed_read(cli, fixture, provider, operation, *, replace=False):
    before = len(fixture.reads)
    fixture.fail_page = provider
    try:
        cli.run(
            "migration",
            operation,
            cli.route,
            *(("--days", "14") if operation == "baseline" else ()),
            *(("--replace",) if replace else ()),
            failure=True,
        )
    finally:
        fixture.fail_page = None
    pages = [status for kind, status, _ in fixture.reads[before:] if kind == provider]
    check(
        pages[:1] == [200] and len(pages) > 1 and set(pages[1:]) == {503},
        "The injected outage did not occur after a successful first page.",
    )


def summarize(report, refs, stages):
    by_ref = {row["id"]: row for row in report["changes"]}
    check(
        len(by_ref) == len(report["changes"]) == len(stages),
        "Unexpected number of comparison rows.",
    )
    totals = Counter()
    compact = {}
    for name, (change, before, after) in stages.items():
        row = by_ref[refs[name]]
        check(
            row["change"] == change and (row["title"] is None) == (after is None),
            "Incorrect change or removed title.",
        )
        for which, expected in (("before", before), ("after", after)):
            value = row[which]
            if expected is None:
                check(value is None, "Absent occurrence has coverage.")
            else:
                check(
                    (value["state"], *(value[c] for c in COUNTS)) == expected,
                    "Coverage or independence count differs.",
                )
                check(
                    value["all_day"] is False
                    and datetime.fromisoformat(value["start"])
                    < datetime.fromisoformat(value["end"]),
                    "Invalid occurrence interval.",
                )
        if before is not None and after is not None:
            same_time = all(
                row["before"][f] == row["after"][f] for f in ("start", "end")
            )
            check(
                same_time == (change != "moved"),
                "A moved instance was paired by its new time.",
            )
        totals[change] += 1
        compact[name] = change
    expected = {change: totals[change] for change in CHANGES}
    check(
        {key: report["summary"][key] for key in CHANGES} == expected,
        "Comparison summary disagrees with its rows.",
    )
    return {"counts": expected, "changes": compact}


def exercise(binary, root, service):
    cli = LocalCLI(binary, root / "observation", service)
    before = service.destination_witness()
    refs = review(cli, service)
    failed_read(cli, service, "google", "baseline")
    cli.run("migration", "compare", cli.route, failure=True)
    start = len(service.reads)
    saved = cli.run("migration", "baseline", cli.route, "--days", "14")["baseline"]
    reads = service.reads[start:]
    check(
        [(p, s) for p, s, _ in reads] == [("google", 200), ("outlook", 200)]
        and reads[0][2] == reads[1][2],
        "The baseline did not read both complete provider windows.",
    )
    window = reads[0][2]
    linked = ("confirmed_legacy", 1, 0, 0)
    independent = ("confirmed_legacy", 1, 0, 1)
    absent = ("uncovered", 0, 0, 0)
    states = {
        "survivor": linked,
        "lost": independent,
        "moved": linked,
        "sibling": linked,
        "possible": ("needs_review", 0, 1, 0),
        "removed": absent,
    }
    stable = {name: ("unchanged", state, state) for name, state in states.items()}
    report, current = compare(cli, service)
    check(current == window, "Comparison shifted the saved baseline window.")
    initial = summarize(report, refs, stable)
    cli.observing()
    check(
        service.destination_witness() == before,
        "Initial observation changed a destination.",
    )

    service.pause_simulation()
    report, current = compare(cli, service)
    check(current == window, "The changed snapshot used a different UTC window.")
    (added,) = [
        r
        for r in report["changes"]
        if r["change"] == "added" and r["title"] == "Invented added"
    ]
    check(
        added["id"] not in refs.values(),
        "An added original reused an existing occurrence identity.",
    )
    refs["added"] = added["id"]
    altered = {
        **stable,
        "lost": ("coverage_changed", independent, ("uncovered", 0, 0, 1)),
        "moved": ("moved", linked, ("stale", 0, 0, 0)),
        "removed": ("removed", absent, None),
        "added": ("added", None, absent),
    }
    paused = summarize(report, refs, altered)
    coverage_evidence = {
        name: {
            which: {k: row[which][k] for k in ("state", *COUNTS)}
            for which in ("before", "after")
        }
        for name in ("survivor", "lost", "moved", "sibling", "possible")
        for row in report["changes"]
        if row["id"] == refs[name]
    }
    during = service.destination_witness(missing={"legacy-lost"})
    cli.observing()
    for provider in WINDOWS:
        failed_read(cli, service, provider, "compare")
    failed_read(cli, service, "outlook", "baseline", replace=True)
    check(
        service.destination_witness(missing={"legacy-lost"}) == during,
        "Failed reads changed destination identities.",
    )

    service.restore()
    report, current = compare(cli, service)
    check(current == window, "Restoration shifted the comparison window.")
    check(
        report["baseline"] == saved,
        "A failed replacement changed the valid saved baseline.",
    )
    restored = summarize(report, refs, stable)
    after = service.destination_witness()
    check(before == after, "Restored destination identities or fields changed.")
    cli.observing()
    days = (window[1].astimezone().date() - window[0].astimezone().date()).days
    check(days == 14, "The requested 14-day comparison window was ignored.")
    return {
        "fixture": "Invented Google and Outlook calendars",
        "observation": True,
        "disabled_routes": 1,
        "window_days": 14,
        "same_saved_utc_window": True,
        "initial": initial,
        "after_external_changes": paused,
        "coverage_evidence": coverage_evidence,
        "restored": restored,
        "destination_identity_digests": {
            "initial": before,
            "after_external_changes": during,
            "restored": after,
        },
        "unchanged_destination_records_verified_in_full": True,
        "source_and_destination_partial_page_failures_rejected": True,
        "failed_replacement_preserved_saved_baseline": True,
        "provider_window_responses": {
            p: dict(Counter(str(s) for name, s, _ in service.reads if name == p))
            for p in WINDOWS
        },
        "provider_http_methods": dict(service.methods),
        "provider_mutation_requests": len(service.mutation_requests),
        "provider_writes": len(service.history),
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
        / "dist/migration-coverage/read-only-rehearsal.json",
    )
    args = parser.parse_args()
    service = Scenario()
    thread = threading.Thread(target=service.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="migration-observation-") as directory:
            receipt = exercise(
                args.binary.resolve(strict=True), Path(directory), service
            )
    finally:
        service.shutdown()
        thread.join(timeout=5)
        service.server_close()
    args.report.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", dir=args.report.parent, delete=False, encoding="utf-8"
    ) as out:
        json.dump(receipt, out, indent=2)
        out.write("\n")
    Path(out.name).replace(args.report)
    print(f"Read-only migration rehearsal passed. Receipt: {args.report}")


if __name__ == "__main__":
    main()
