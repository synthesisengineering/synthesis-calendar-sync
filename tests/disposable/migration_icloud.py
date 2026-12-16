"""Check read-only migration baselines with iCloud as both source and destination."""

import argparse
import json
import subprocess
import tempfile
import threading
from collections import Counter
from copy import deepcopy
from datetime import UTC, date, datetime, time, timedelta, timezone
from pathlib import Path
from xml.etree import ElementTree as ET

from calendars import DAY, Calendars, Handler, cloud_event, ics
from failover import Device, check

CALDAV = "{urn:ietf:params:xml:ns:caldav}"
# This fixed-offset IANA zone lets the Python fixture run without a system tzdata
# installation. The application still resolves the named zone itself.
ZONE_NAME = "Pacific/Honolulu"
ZONE = timezone(-timedelta(hours=10), ZONE_NAME)
FIRST = date.fromisoformat(DAY)
END = FIRST + timedelta(days=1)
LEGACY = "https://calendar.notion.so/calendar/example"


def local(day, hour=0, minute=0):
    return datetime.combine(day, time(hour, minute), ZONE).astimezone(UTC)


def utc(value):
    return value.isoformat().replace("+00:00", "Z")


class DavAudit(Handler):
    def handle_api(self):
        with self.server.lock:
            provider = self.path.split("/", 2)[1]
            self.server.methods[(provider, self.command)] += 1
        super().handle_api()

    def dav(self, method, path, body):
        if method == "REPORT" and path == ["calendars", "family"]:
            query = ET.fromstring(body)
            if query.tag == CALDAV + "calendar-query":
                limit = query.find(".//" + CALDAV + "time-range")
                expand = query.find(".//" + CALDAV + "expand")
                check(
                    limit is not None
                    and expand is not None
                    and limit.attrib == expand.attrib,
                    "CalDAV coverage must request bounded recurrence expansion.",
                )
                window = tuple(
                    datetime.strptime(limit.attrib[k], "%Y%m%dT%H%M%SZ").replace(
                        tzinfo=UTC
                    )
                    for k in ("start", "end")
                )
                reply = super().dav(method, path, body)
                fault = self.server.fault
                if fault == "unavailable":
                    reply = (503, b"", "text/plain", None)
                elif fault == "incomplete":
                    # Preserve successful rows, followed by a failed resource in the same multistatus.
                    status, xml, mime, tag = reply
                    missing = "<D:response><D:href>/icloud/calendars/family/missing.ics</D:href><D:status>HTTP/1.1 503 Service Unavailable</D:status></D:response>"
                    reply = (
                        status,
                        xml.replace("</D:multistatus>", missing + "</D:multistatus>"),
                        mime,
                        tag,
                    )
                self.server.windows.append(("icloud", window, fault or "complete"))
                return reply
        return super().dav(method, path, body)

    def cloud(self, kind, method, path, query, body):
        reply = super().cloud(kind, method, path, query, body)
        if (
            kind == "outlook"
            and method == "GET"
            and path == ["me", "calendars", "office", "calendarView"]
        ):
            check(reply[0] == 200, "Unexpected Outlook fixture read failure.")
            window = tuple(
                datetime.fromisoformat(query[k][0]).astimezone(UTC)
                for k in ("startDateTime", "endDateTime")
            )
            self.server.windows.append(("outlook", window, "complete"))
        return reply


class Fixture(Calendars):
    def __init__(self, source):
        super().__init__(handler=DavAudit)
        self.windows = []
        self.methods = Counter()
        self.fault = None
        self.records = {"google": {}, "icloud": {}, "outlook": {}}
        self.source = source
        self.destination = "outlook" if source == "icloud" else "icloud"
        timed = local(END + timedelta(days=1), 10)
        self.put_fixture(source, "day", "Invented family day", FIRST, END)
        self.put_fixture(
            source, "hour", "Invented planning hour", timed, timed + timedelta(hours=1)
        )
        self.block_id = self.put_fixture(
            self.destination, "day-block", "Busy", FIRST, END, notes=LEGACY
        )
        self.put_fixture(
            self.destination,
            "hour-block",
            "Busy",
            timed,
            timed + timedelta(hours=1),
            notes=LEGACY,
        )
        self.put_fixture(
            self.destination,
            "invite",
            "Invented evening invitation",
            local(FIRST, 23, 30),
            local(FIRST, 23, 45),
            invited=True,
        )
        self.put_fixture(
            self.destination,
            "outside",
            "Invented next-day invitation",
            local(END),
            local(END, 0, 15),
            invited=True,
        )

    def put_fixture(self, kind, ident, title, start, end, *, notes="", invited=False):
        day = not isinstance(start, datetime)
        if kind == "icloud":
            native = ident + ".ics"
            text = ics(
                ident + "@fixture.invalid",
                title,
                start.isoformat() if day else utc(start),
                end.isoformat() if day else utc(end),
                notes,
            )
            if day:
                text = text.replace("\r\nDTSTART:", "\r\nDTSTART;VALUE=DATE:").replace(
                    "\r\nDTEND:", "\r\nDTEND;VALUE=DATE:"
                )
            if invited:
                text = text.replace(
                    "END:VEVENT",
                    "ATTENDEE;PARTSTAT=ACCEPTED:mailto:invitee@fixture.invalid\r\nEND:VEVENT",
                )
            self.records[kind][native] = (text, '"sample-etag"')
        else:
            native = ident
            event = cloud_event(
                kind,
                ident,
                title,
                utc(local(start) if day else start),
                utc(local(end) if day else end),
            )
            if day:
                event.update(
                    isAllDay=True,
                    originalStartTimeZone="Pacific Standard Time",
                    originalEndTimeZone="Pacific Standard Time",
                )
            if notes:
                event["bodyPreview"] = notes
            if invited:
                event["attendees"] = [
                    {"emailAddress": {"address": "invitee@fixture.invalid"}}
                ]
            self.records[kind][native] = event
        return native


def complete_read(device, service, *args, expected=None):
    first = len(service.windows)
    report = device.run("migration", *args)
    reads = service.windows[first:]
    check(
        [r[0] for r in reads] == [service.source, service.destination]
        and all(r[2] == "complete" for r in reads)
        and reads[0][1] == reads[1][1]
        and (expected is None or reads[0][1] == expected),
        "Both providers must read the same complete, saved UTC window.",
    )
    return report, reads[0][1]


def verify_compare(device, service, route, refs, saved, window, covered):
    report, _ = complete_read(device, service, "compare", route, expected=window)
    check(
        report["baseline"] == saved
        and report["provider_writes"] == 0
        and report["sample"] is False
        and report["simulated_unblock"] is False,
        "The original provider baseline was replaced or the data was simulated by the CLI.",
    )
    rows = {r["id"]: r for r in report["changes"]}
    check(
        set(rows) == set(refs.values()) and len(report["changes"]) == 2,
        "Unexpected change in source identities.",
    )
    day, hour = rows[refs["day"]], rows[refs["hour"]]
    for key, has_block in (("before", True), ("after", covered)):
        result = day[key]
        check(
            result
            == {
                "state": "confirmed_legacy" if has_block else "uncovered",
                "start": FIRST.isoformat(),
                "end": END.isoformat(),
                "all_day": True,
                "matched_blocks": int(has_block),
                "possible_blocks": 0,
                "independent_events": 1,
            },
            "A civil date, exclusive end, independent invitation or coverage count changed.",
        )
    check(
        hour["change"] == "unchanged"
        and hour["before"] == hour["after"]
        and hour["after"]["all_day"] is False
        and hour["after"]["matched_blocks"] == 1
        and hour["after"]["state"] == "confirmed_legacy"
        and hour["after"]["independent_events"] == 0
        and day["change"] == ("unchanged" if covered else "coverage_changed"),
        "The surviving timed original or date-only change was misclassified.",
    )
    expected = {
        "unchanged": 1 + int(covered),
        "coverage_changed": int(not covered),
        "added": 0,
        "removed": 0,
        "moved": 0,
    }
    check(
        report["summary"] == expected,
        "Comparison counts disagree with the observed originals.",
    )
    return expected


def refuse_incomplete(device, service, route, fault):
    service.fault = fault
    try:
        for args in (
            ("baseline", route, "--days", "8", "--replace"),
            ("compare", route),
        ):
            first = len(service.windows)
            result = subprocess.run(
                [*device.command, "migration", *args],
                env=device.env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=40,
                check=False,
            )
            seen = service.windows[first:]
            check(
                result.returncode != 0
                and not result.stdout.strip()
                and isinstance(json.loads(result.stderr).get("error"), str)
                and any(
                    kind == "icloud" and status == fault for kind, _, status in seen
                ),
                "Incomplete CalDAV REPORT produced a baseline or comparison.",
            )
    finally:
        service.fault = None


def exercise(binary, root, service):
    device = Device(binary, root, service.source, service)
    device.env["TZ"] = ZONE_NAME
    addr = {"outlook": "outlook/office", "icloud": "icloud/" + service.apple_calendar}
    route = device.run(
        "route",
        "add",
        "--from",
        addr[service.source],
        "--to",
        addr[service.destination],
        "--policy",
        "busy",
    )["id"]
    originals = deepcopy(service.records)
    review, _ = complete_read(device, service, "review", route, "--days", "14")
    check(
        review["mode"] == "observation"
        and review["sample"] is False
        and len(review["rows"]) == 2,
        "The test requires two invented original events in observation.",
    )
    refs = {}
    for row in review["rows"]:
        role = "day" if row["all_day"] else "hour"
        refs[role] = row["id"]
        if role == "day":
            check(
                (row["start"], row["end"]) == (FIRST.isoformat(), END.isoformat())
                and {c["title"] for c in row["candidates"]}
                == {"Busy", "Invented evening invitation"},
                "A timed overlap near local midnight was omitted or included beyond the exclusive end.",
            )
        (block,) = [c for c in row["candidates"] if c["kind"] == "possible_notion"]
        device.run("migration", "confirm", block["id"])
        if role == "day":
            (invitation,) = [c for c in row["candidates"] if c["kind"] == "overlap"]
            device.run("migration", "independent", invitation["id"])
    recorded, window = complete_read(device, service, "baseline", route, "--days", "14")
    saved = recorded["baseline"]
    check(
        saved["occurrence_count"] == 2 and saved["window"]["timezone"] == ZONE_NAME,
        "The two-original baseline did not record the intended civil time zone.",
    )
    initial = verify_compare(device, service, route, refs, saved, window, True)
    with service.lock:
        legacy = service.records[service.destination].pop(service.block_id)
    expected = deepcopy(originals)
    del expected[service.destination][service.block_id]
    changed = verify_compare(device, service, route, refs, saved, window, False)
    for fault in ("unavailable", "incomplete"):
        refuse_incomplete(device, service, route, fault)
        verify_compare(device, service, route, refs, saved, window, False)
        check(
            service.records == expected,
            "A provider record changed during failure recovery.",
        )
    with service.lock:
        service.records[service.destination][service.block_id] = legacy
    restored = verify_compare(device, service, route, refs, saved, window, True)
    status = device.run("status")
    check(
        service.records == originals
        and not service.mutation_requests
        and not service.history,
        "Read-only rehearsal changed a calendar record, href, ETag or invitation.",
    )
    check(
        status["build_mode"] == "disposable"
        and status["migration"]["observation"]
        and not status["coordination"]["attached"]
        and [(r["id"], r["enabled"], r["reviewed"]) for r in status["routes"]]
        == [(route, False, False)],
        "A direction was approved or an authority was attached.",
    )
    check(
        set(service.methods)
        <= {
            ("icloud", "REPORT"),
            ("icloud", "PROPFIND"),
            ("icloud", "GET"),
            ("outlook", "GET"),
        }
        and service.methods[("icloud", "REPORT")] > 0
        and service.methods[("outlook", "GET")] > 0,
        "Unexpected request on the fixture service.",
    )
    return {
        "initial": initial,
        "after_removed_legacy": changed,
        "restored": restored,
        "all_day_exclusive_end_verified": True,
        "late_local_invitation_independent": True,
        "next_day_invitation_excluded": True,
        "original_baseline_survived_503_and_incomplete_207": True,
        "unchanged_provider_records": sum(len(v) for v in originals.values()),
        "icloud_window_reports": dict(
            Counter(f for kind, _, f in service.windows if kind == "icloud")
        ),
        "http_requests": {
            f"{p} {m}": n for (p, m), n in sorted(service.methods.items())
        },
        "provider_mutation_requests": len(service.mutation_requests),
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
        / "dist/migration-comparison/icloud-read-only.json",
    )
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    receipt = {}
    with tempfile.TemporaryDirectory(prefix="migration-icloud-") as directory:
        for source in ("icloud", "outlook"):
            with Fixture(source) as service:
                thread = threading.Thread(target=service.serve_forever, daemon=True)
                thread.start()
                try:
                    receipt[f"{source}_to_{service.destination}"] = exercise(
                        binary, Path(directory), service
                    )
                finally:
                    service.shutdown()
                    thread.join(timeout=5)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        "w", encoding="utf-8", dir=args.report.parent, delete=False
    ) as out:
        json.dump(receipt, out, indent=2)
        out.write("\n")
    Path(out.name).replace(args.report)
    print(f"iCloud migration checks passed in both directions. Receipt: {args.report}")


if __name__ == "__main__":
    main()
