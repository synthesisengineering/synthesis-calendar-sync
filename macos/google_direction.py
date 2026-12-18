"""Synthesis Calendar Sync. One private, primary-to-primary Google direction on this Mac."""

import argparse
import asyncio
import fcntl
import hashlib
import hmac
import importlib.metadata
import json
import logging
import os
import plistlib
import re
import secrets
import sys
import time
from collections import Counter
from datetime import UTC, datetime, timedelta
from pathlib import Path
from zoneinfo import ZoneInfo

BASE = (
    Path.home()
    / "Library/Application Support/org.Synthesis-Work.Calendar-Sync/google-direction"
)
STATE = BASE / "ownership.json"
FIELDS = (
    "id,iCalUID,etag,status,eventType,start,end,summary,visibility,transparency,description,htmlLink,"
    "creator,organizer,attendees,attendeesOmitted,location,attachments,conferenceData,"
    "recurrence,recurringEventId,originalStartTime,created,updated,"
    "reminders,extendedProperties,source,locked"
)
TAG = "scsOccurrenceV1"


class Halt(Exception):
    """Static, non-identifying messages only."""


def check(ok, message):
    if not ok:
        raise Halt(message)


def digest(key, *parts):
    return hmac.new(
        bytes.fromhex(key), "\0".join(parts).encode(), hashlib.sha256
    ).hexdigest()


def default_zone():
    """Use the operating system's IANA name when provisioning a new worker."""
    try:
        tail = str(Path("/etc/localtime").resolve(strict=True)).partition("/zoneinfo/")[
            2
        ]
        if tail:
            return ZoneInfo(tail).key
    except (OSError, KeyError, ValueError):
        pass
    return None


def stamp(t):
    return datetime.fromtimestamp(t, UTC).isoformat()


def timestamp(t):
    value = datetime.fromisoformat(t)
    check(value.tzinfo and not value.microsecond, "ambiguous time")
    return int(value.timestamp())


def instant(t, zone):
    if "dateTime" in t:
        return timestamp(t["dateTime"])
    return int(datetime.fromisoformat(t["date"]).replace(tzinfo=zone).timestamp())


def period(row, zone):
    a, b = instant(row["start"], zone), instant(row["end"], zone)
    check(a < b, "invalid interval")
    return a, b


def notion(x):
    s = x.get("description", "")
    return bool(
        re.search(
            r"(?i)(?:^|\n)\s*event blocked with (?:<[^>]+>)*notion calendar\b|"
            r"https://(?:www\.)?notion\.com/product/calendar\?[^\"'\s]*\bsource=blockedEvent\b|"
            r"https://(?:calendar\.notion\.(?:so|com)|cron\.com)/[^\s]*blockedEvent\b",
            s,
        )
    )


def marker_kind(x):
    """Negative evidence is enough to reject a source, never to adopt it."""
    private = x.get("extendedProperties", {}).get("private", {})
    note = str(x.get("description") or "").casefold()
    if TAG in private:
        return "paired"
    if (
        "scsMirrorKey" in private
        or str(x.get("iCalUID", ""))
        .lower()
        .endswith(("@agenda.invalid", "@calendar-sync.synthesiswork.org"))
        or any(k.casefold().startswith(("scs", "synthesis")) for k in private)
        or "scsAgenda" in private
        or re.fullmatch(r"5c5[0-9a-f]{64}", x.get("id", ""))
    ):
        return "copy"
    if notion(x):
        return "notion"
    if any(
        m in note
        for m in (
            "synthesis-calendar-sync",
            "x-synthesis-",
            "synthesis calendar sync",
            "onecal.io/",
            "calendarbridge.com/",
            "reclaim.ai/",
            "synced from ",
            "event blocked with ",
            "blocked by notion",
            "scs1-",
            "scs2-",
            "urn:synthesiswork:calendar-sync:",
        )
    ):
        return "foreign"
    return None


def provenance(x):
    kind = marker_kind(x)
    if kind:
        return kind
    if x.get("_decision") in ("original", "copy", "local"):
        return x["_decision"]
    if x.get("attendeesOmitted") or x.get("locked"):
        return "review"
    known_meeting = (
        x.get("organizer", {}).get("email")
        and any(
            a.get("self") and a.get("responseStatus") in ("accepted", "tentative")
            for a in x.get("attendees", [])
        )
        and any(
            a.get("email") and not a.get("self") and not a.get("resource")
            for a in x.get("attendees", [])
        )
    )
    if known_meeting or x.get("eventType") in ("focusTime", "outOfOffice"):
        return "original"
    name = (x.get("summary") or "").casefold().strip()
    if name in {
        "",
        "busy",
        "blocked",
        "private event",
        "private",
        "unavailable",
        "hold",
        "reserved",
        "reservation",
        "no title",
        "occupé",
        "ocupado",
        "belegt",
        "不可用",
        "予定あり",
        "व्यस्त",
    } or name.startswith(("busy ", "busy:", "blocked ", "[busy]", "🔒", "⛔")):
        return "review"
    return "original"


def placeholder(x):
    return provenance(x) != "original"


def marker_mac(key, *parts):
    message = b""
    for part in parts:
        encoded = part.encode()
        message += len(encoded).to_bytes(4, "big") + encoded
    return hmac.new(bytes.fromhex(key), message, hashlib.sha256).hexdigest()


def reference(key, account, slot):
    return marker_mac(key, "calendar-v2/occurrence", account, slot)


def bound_tag(key, account, eid, slot, generation, span):
    """Destination-specific reference plus a MAC binding the object and time."""
    ref = reference(key, account, slot)
    proof = marker_mac(
        key,
        "calendar-v2/busy",
        account,
        eid,
        generation,
        ref,
        str(span[0]),
        str(span[1]),
        "private",
        "opaque",
    )
    return f"v2.{generation}.{ref}.{proof}"


def recover_tag(key, account, row, slot, zone):
    tag = row.get("extendedProperties", {}).get("private", {}).get(TAG, "")
    check(
        isinstance(tag, str)
        and re.fullmatch(r"v2\.[0-9]{1,12}\.[0-9a-f]{64}\.[0-9a-f]{64}", tag),
        "unverifiable marker",
    )
    gen = tag.split(".")[1]
    eid = "5c5" + digest(key, "id", slot, gen)
    span = list(period(row, zone))
    check(
        row.get("id") == eid
        and hmac.compare_digest(tag, bound_tag(key, account, eid, slot, gen, span)),
        "unverified destination",
    )
    record = {"id": eid, "span": span, "tag": tag}
    record["etag"] = verify(row, record, account, zone)
    return record


def opaque(x):
    return (
        x.get("status") != "cancelled"
        and x.get("transparency") != "transparent"
        and x.get("eventType") != "workingLocation"
        and not any(
            a.get("self") and a.get("responseStatus") == "declined"
            for a in x.get("attendees", [])
        )
    )


def union(values):
    spans = []
    for a, b in sorted(values):
        if spans and spans[-1][1] >= a:
            spans[-1] = (spans[-1][0], max(b, spans[-1][1]))
        elif a < b:
            spans.append((a, b))
    return spans


def missing(span, busy):
    a, b = span
    for left, right in busy:
        if left >= b or a >= b:
            break
        if a < left:
            yield a, left
        a = max(a, right)
    if a < b:
        yield a, b


def plan(originals, occupied):
    # Keep occurrence boundaries. Never reserve a shared minute twice.
    desired = {}
    coverage = union(occupied)
    for a, b, key in sorted(originals, key=lambda x: (x[0], -x[1], x[2])):
        for number, pair in enumerate(missing((a, b), coverage)):
            desired[f"{key}.{number}"] = pair
        coverage = union([*coverage, (a, b)])
    return desired


def atomic(path, data):
    tmp = path.with_name(path.name + "." + secrets.token_hex(8))
    with tmp.open("x") as fp:
        json.dump(data, fp, separators=(",", ":"), sort_keys=True)
        fp.flush()
        os.fsync(fp.fileno())
    os.replace(tmp, path)


def save(state, ledger=None):
    atomic(STATE if ledger is None else ledger, state)


def workspace():
    check(
        importlib.metadata.version("workspace-mcp") == "2.1.0",
        "connector version changed",
    )
    config = Path.home() / "Library/LaunchAgents/com.synthesis.workspace-mcp.plist"
    env = plistlib.loads(config.read_bytes())["EnvironmentVariables"]
    for name in ("GOOGLE_CLIENT_SECRET_PATH", "GOOGLE_MCP_CREDENTIALS_DIR"):
        os.environ[name] = env[name]


def api(email, write, zone):
    from auth.google_auth import get_authenticated_google_service
    from auth.scopes import CALENDAR_EVENTS_SCOPE, CALENDAR_READONLY_SCOPE

    scopes = [CALENDAR_READONLY_SCOPE]
    if write:
        scopes.append(CALENDAR_EVENTS_SCOPE)
    service, identity = asyncio.run(
        get_authenticated_google_service(
            "calendar", "v3", "SynthesisCalendarSync", email, scopes
        )
    )
    cal = (
        service.calendarList()
        .get(calendarId="primary", fields="id,primary,accessRole,timeZone")
        .execute()
    )
    check(
        identity == email == cal["id"]
        and cal["primary"]
        and cal["accessRole"] == "owner"
        and cal["timeZone"] == zone.key,
        "wrong Google primary or time zone",
    )
    return service


def events(service, lo, hi):
    rows, seen = {}, set()
    page = None
    while True:
        data = (
            service.events()
            .list(
                calendarId="primary",
                timeMin=stamp(lo),
                timeMax=stamp(hi),
                singleEvents=True,
                showDeleted=False,
                maxResults=1500,
                pageToken=page,
                fields=f"nextPageToken,items({FIELDS})",
            )
            .execute()
        )
        for row in data["items"]:
            check(
                row["id"] not in rows and not row.get("attendeesOmitted"),
                "incomplete event list",
            )
            rows[row["id"]] = row
        page = data.get("nextPageToken")
        if not page:
            return rows
        check(page not in seen and len(seen) < 20, "pagination failure")
        seen.add(page)


def availability(service, lo, hi):
    data = (
        service.freebusy()
        .query(
            body={
                "timeMin": stamp(lo),
                "timeMax": stamp(hi),
                "items": [{"id": "primary"}],
            }
        )
        .execute()
    )
    check(
        timestamp(data["timeMin"]) == lo and timestamp(data["timeMax"]) == hi,
        "free/busy range changed",
    )
    cal = data["calendars"]["primary"]
    check(not cal.get("errors"), "free/busy incomplete")
    return union((timestamp(x["start"]), timestamp(x["end"])) for x in cal["busy"])


def read_calendar(service, lo, hi, zone):
    rows = events(service, lo, hi)
    busy = availability(service, lo, hi)
    listed = union(
        (max(a, lo), min(b, hi))
        for x in rows.values()
        if opaque(x)
        for a, b in [period(x, zone)]
    )
    check(busy == listed, "calendar entries disagree with free/busy")
    return rows, busy


def verify(x, rec, account, zone):
    check(
        x["id"] == rec["id"]
        and x["etag"]
        and x["status"] == "confirmed"
        and x["creator"]["email"] == x["organizer"]["email"] == account
        and x.get("summary") == "Busy"
        and x["visibility"] == "private"
        and opaque(x)
        and x.get("eventType", "default") == "default"
        and x.get("extendedProperties", {}).get("private", {}) == {TAG: rec["tag"]}
        and not x.get("extendedProperties", {}).get("shared")
        and list(period(x, zone)) == rec["span"]
        and not x["reminders"]["useDefault"]
        and not x["reminders"].get("overrides")
        and not any(
            x.get(k)
            for k in (
                "description",
                "location",
                "attendees",
                "attendeesOmitted",
                "attachments",
                "conferenceData",
                "recurrence",
                "recurringEventId",
                "source",
                "locked",
            )
        )
        and ("etag" not in rec or rec["etag"] == x["etag"]),
        "owned block changed",
    )
    return x["etag"]


def fetch(service, eid):
    try:
        row = (
            service.events()
            .get(calendarId="primary", eventId=eid, fields=FIELDS)
            .execute()
        )
        return row if row.get("status") != "cancelled" else None
    except Exception as exc:
        if getattr(exc, "status_code", None) in (404, 410):
            return None
        raise


def body(rec):
    a, b = rec["span"]
    return {
        "id": rec["id"],
        "summary": "Busy",
        "visibility": "private",
        "transparency": "opaque",
        "start": {"dateTime": stamp(a)},
        "end": {"dateTime": stamp(b)},
        "reminders": {"useDefault": False},
        "extendedProperties": {"private": {TAG: rec["tag"]}},
    }


def finish_pending(state, dest, zone, ledger=None, *, persist=True):
    op = state["pending"]
    slot, rec = op["slot"], op["record"]
    value = fetch(dest, rec["id"])
    if op["action"] == "retire":
        check(value is None, "retirement needs review")
        del state["owned"][slot]
        state["generation"][slot] = state["generation"].get(slot, 0) + 1
    else:
        check(value is not None, "unconfirmed write, no automatic replay")
        rec["etag"] = verify(value, rec, state["destination"], zone)
        state["owned"][slot] = rec
    state["pending"] = None
    if persist:
        save(state, ledger)


def change(state, dest, zone, action, slot, span=None, *, ledger=None, issue=None):
    key = state["key"]
    old = state["owned"].get(slot)
    if action == "create":
        check(not old, "existing receipt")
        gen = str(state["generation"].get(slot, 0))
        rec = {
            "id": "5c5" + digest(key, "id", slot, gen),
            "tag": bound_tag(
                key,
                state["destination"],
                "5c5" + digest(key, "id", slot, gen),
                slot,
                gen,
                span,
            ),
            "span": list(span),
        }
        request = dest.events().insert(
            calendarId="primary", body=body(rec), sendUpdates="none"
        )
    else:
        check(old and action in ("retire", "move"), "unknown operation")
        row = fetch(dest, old["id"])
        check(row is not None, "owned event missing")
        etag = verify(row, old, state["destination"], zone)
        if old["tag"].startswith("v2."):
            recover_tag(key, state["destination"], row, slot, zone)
        params = {"calendarId": "primary", "eventId": old["id"], "sendUpdates": "none"}
        rec = old.copy()
        if action == "retire":
            request = dest.events().delete(**params)
        else:
            rec.pop("etag")
            rec["span"] = list(span)
            patch = {k: v for k, v in body(rec).items() if k in ("start", "end")}
            if old["tag"].startswith("v2."):
                rec["tag"] = bound_tag(
                    key,
                    state["destination"],
                    rec["id"],
                    slot,
                    old["tag"].split(".")[1],
                    span,
                )
                patch["extendedProperties"] = body(rec)["extendedProperties"]
            request = dest.events().patch(**params, body=patch)
        request.headers["If-Match"] = etag
    if span:
        a, b = span
        occupants = events(dest, a, b)
        check(
            not any(opaque(v) and k != rec["id"] for k, v in occupants.items()),
            "slot filled during sync",
        )
        if not old or max(old["span"][0], a) >= min(old["span"][1], b):
            check(not availability(dest, a, b), "new busy time during sync")
    state["pending"] = {"action": action, "slot": slot, "record": rec}
    if issue is None:
        save(state, ledger)
    else:
        check(ledger is None, "cannot mix local and paired ownership")
        issue(state["pending"])
    request.execute(num_retries=0)
    if span:
        present = events(dest, *span)
        check(
            rec["id"] in present
            and not any(opaque(x) and eid != rec["id"] for eid, x in present.items()),
            "destination changed during write",
        )
    finish_pending(state, dest, zone, ledger, persist=issue is None)


def snapshot(state, src, dest, zone, now):
    today = datetime.fromtimestamp(now, zone)
    lo = int(today.replace(hour=0, minute=0, second=0, microsecond=0).timestamp())
    hi = int((today + timedelta(days=30)).timestamp())
    source, source_busy = read_calendar(src, lo, hi, zone)
    check(source, "empty source requires review")
    copies, originals = [], []
    for eid, x in source.items():
        if not opaque(x):
            continue
        a, b = period(x, zone)
        if b <= now:
            continue
        if placeholder(x):
            copies.append((a, b))
            continue
        check(
            not list(missing((max(lo, a), min(hi, b)), source_busy)), "source not busy"
        )
        originals.append((a, b, digest(state["key"], "occurrence", eid)))
    end = max([hi] + [b for _, b, _ in originals])
    check(end - hi <= 14 * 86400, "long event requires review")
    start = min([lo] + [a for a, _, _ in originals])
    check(lo - start <= 14 * 86400, "long event requires review")
    target, busy = read_calendar(dest, start, end, zone)
    unowned = target.copy()
    owned = state["owned"]
    echo = []
    for slot, rec in owned.items():
        a, b = rec["span"]
        if b <= now:
            continue
        if b > start and a < end:
            x = unowned.pop(rec["id"], None)
            check(x is not None, "owned block missing in snapshot")
            verify(x, rec, state["destination"], zone)
            if (a, b) in copies:
                echo.append(slot)
    check(
        not any(
            TAG in x.get("extendedProperties", {}).get("private", {})
            for x in unowned.values()
            if period(x, zone)[1] > now
        ),
        "untracked Synthesis event",
    )
    other = union(period(x, zone) for x in unowned.values() if opaque(x))
    wanted = plan(originals, other)
    creates, moves, retires = [], [], []
    for slot, pair in sorted(wanted.items(), key=lambda item: item[1]):
        if slot not in owned:
            creates.append((slot, pair))
        elif list(pair) != owned[slot]["span"]:
            moves.append((slot, pair))
    for slot, rec in owned.items():
        if slot not in wanted and now < rec["span"][0] < hi:
            retires.append(slot)
    gaps = plan(originals, busy)
    marked = Counter(
        period(x, zone) for x in unowned.values() if notion(x) and opaque(x)
    )
    duplicates = sum(marked[a, b] > 1 for a, b, _ in originals)
    report = {
        "at": now,
        "horizon": hi,
        "originals": len(originals),
        "incoming": len(copies),
        "destination": len(target),
        "priorDuplicates": duplicates,
        "owned": len(owned),
        "echoed": len(echo),
        "missing": len(gaps),
        "minutes": sum(b - a for a, b in gaps.values()) // 60,
        "creates": len(creates),
        "moves": len(moves),
        "retirements": len(retires),
    }
    proposal = [
        state["source"],
        state["destination"],
        # An identical gap after a withdrawn trial has a different Google ID.
        # Require another preview, even if the affected times have not changed.
        sorted(state["generation"].items()),
        sorted((slot, rec["id"], rec["etag"]) for slot, rec in owned.items()),
        creates,
        moves,
        retires,
        sorted(echo),
    ]
    report["digest"] = digest(state["key"], "preview", json.dumps(proposal))
    return report, creates, moves, retires


def reconcile(state, src, dest, zone, now, action, approval):
    if state.get("pending"):
        finish_pending(state, dest, zone)
    result, creates, moves, retires = snapshot(state, src, dest, zone, now)
    if action == "preview":
        return result
    if action == "withdraw-first":
        slot = state.get("first")
        check(
            not state["enabled"]
            and slot
            and list(state["owned"]) == [slot]
            and state["owned"][slot]["id"] == approval,
            "unverified first block",
        )
        change(state, dest, zone, "retire", slot)
        state.pop("first")
        save(state)
        after = snapshot(state, src, dest, zone, now)[0]
        after.pop("digest")
        return after
    check(not result["echoed"], "possible reverse copy, paused")
    if action in ("first", "enable"):
        check(
            not state["enabled"]
            and approval == result["digest"]
            and not moves
            and not retires,
            "preview changed",
        )
        if action == "first":
            check(
                not state["owned"] and not state.get("first") and creates,
                "invalid first block",
            )
            slot, span = creates[0]
            check(span[0] > now, "first appointment already started")
            state["first"] = slot
            change(state, dest, zone, "create", slot, span)
            after = snapshot(state, src, dest, zone, now)[0]
            # A third-party copy can arrive after the immediate Google readback.
            # Only a separate, post-observation preview can authorize activation.
            after.pop("digest")
            check(
                after["minutes"] == result["minutes"] - (span[1] - span[0]) // 60,
                "unexpected first coverage",
            )
            return after
    else:
        check(action == "sync" and state["enabled"], "direction disabled")
        check(len(creates) + len(moves) + len(retires) <= 24, "batch requires review")
    check(len(creates) <= 500, "large transfer requires review")
    state["absent"] = {k: state["absent"].get(k, now) for k in retires}
    save(state)
    for slot, span in moves:
        change(state, dest, zone, "move", slot, span)
    for slot, span in creates:
        change(state, dest, zone, "create", slot, span)
    for slot in retires:
        if now - state["absent"][slot] >= 600:
            change(state, dest, zone, "retire", slot)
    after = snapshot(state, src, dest, zone, now)[0]
    check(
        not after["echoed"]
        and not after["missing"]
        and not after["creates"]
        and not after["moves"],
        "reconciliation needs review",
    )
    state["enabled"] = True
    state.pop("first", None)
    save(state)
    after.pop("digest")
    return after


def private(path):
    st = path.stat()
    check(
        path.resolve() == path and st.st_uid == os.getuid() and not st.st_mode & 0o077,
        "invalid file permissions",
    )


def run(args):
    if args.action == "prepare":
        check(
            not STATE.exists()
            and args.source
            and args.destination
            and args.source.casefold() != args.destination.casefold(),
            "invalid new direction",
        )
        state = {
            "source": args.source,
            "destination": args.destination,
            "zone": args.zone,
            "key": secrets.token_hex(32),
            "enabled": False,
            "owned": {},
            "pending": None,
            "absent": {},
            "generation": {},
        }
        save(state)
    private(STATE)
    state = json.loads(STATE.read_text())
    if args.action == "pause":
        state["enabled"] = False
        save(state)
        return {"enabled": False}
    if args.action == "sync":
        check(state["enabled"], "direction disabled")
    workspace()
    zone = ZoneInfo(state["zone"])
    src = api(state["source"], False, zone)
    dest = api(state["destination"], args.action not in ("prepare", "preview"), zone)
    action = "preview" if args.action == "prepare" else args.action
    try:
        report = reconcile(
            state, src, dest, zone, int(time.time()), action, args.approve
        )
    except Halt:
        if action == "sync":
            state["enabled"] = False
            save(state)
        raise
    return dict(report, enabled=state["enabled"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "action",
        choices=(
            "prepare",
            "preview",
            "first",
            "withdraw-first",
            "enable",
            "sync",
            "pause",
        ),
    )
    parser.add_argument("--source")
    parser.add_argument("--destination")
    parser.add_argument(
        "--zone", default=default_zone(), required=default_zone() is None
    )
    parser.add_argument("--approve")
    args = parser.parse_args()
    os.umask(0o077)
    logging.disable(logging.CRITICAL)
    if args.action == "prepare":
        BASE.mkdir(mode=0o700, exist_ok=True)
    private(BASE)
    with (BASE / "run.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            output = run(args)
        except Exception as exc:  # noqa: BLE001 - never log provider payloads or authentication errors
            output = {
                "at": int(time.time()),
                "error": str(exc) if isinstance(exc, Halt) else type(exc).__name__,
                "http": getattr(exc, "status_code", None),
            }
        output["mode"] = args.action
        atomic(BASE / "status.json", output)
        print(json.dumps(output, sort_keys=True))
        return int("error" in output)


if __name__ == "__main__":
    sys.exit(main())
