"""One interactive owner action, launched by the desktop app using a private pipe.

This entry point is separate from the scheduled availability worker. It cannot
change settings, edit reservations, or modify an existing series as a whole.
"""

import hashlib
import hmac
import html
import http.client
import json
import logging
import os
import re
import sys
from datetime import datetime, timedelta
from pathlib import Path
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

PROVIDER_ERRORS = (OSError, ValueError, RuntimeError, http.client.HTTPException)
STALE = "This event changed. Close the editor and refresh before acting on it."
UNCERTAIN = (
    "Google did not confirm the change. Refresh this calendar before trying again."
)


class Invalid(Exception):
    """Only fixed, non-identifying messages may be shown in the UI."""


def require(ok, message="Check the event details and try again."):
    if not ok:
        raise Invalid(message)


def text_value(s, limit):
    require(isinstance(s, str) and len(s) <= limit and "\0" not in s)
    return s.strip()


def local_instant(text, zone):
    require(isinstance(text, str) and re.fullmatch(r"\d{4}-\d\d-\d\d \d\d:\d\d", text))
    try:
        wall = datetime.strptime(text, "%Y-%m-%d %H:%M")
    except ValueError:
        raise Invalid("Enter a valid day and time.") from None
    options = set()
    for fold in (0, 1):
        value = wall.replace(tzinfo=zone, fold=fold)
        if datetime.fromtimestamp(value.timestamp(), zone).replace(tzinfo=None) == wall:
            options.add(value.timestamp())
    require(
        len(options) == 1,
        "This time is skipped or repeated by daylight saving. Choose another time.",
    )
    return datetime.fromtimestamp(options.pop(), zone)


def fields(changes, zone, create, source, now):
    allowed = {
        "title",
        "notes",
        "place",
        "when",
        "busy",
        "visibility",
        "reminder",
        "weekly",
        "repeat",
        "event_zone",
        "conference",
        "guests",
    }
    require(isinstance(changes, dict) and changes and set(changes) <= allowed)
    if create:
        require({"title", "when"} <= changes.keys())
    body = {}
    if "title" in changes:
        title = text_value(changes["title"], 1024)
        require(
            title and "\n" not in title and "\r" not in title, "Enter an event title."
        )
        body["summary"] = title
    if "place" in changes:
        body["location"] = text_value(changes["place"], 4096)
    if "reminder" in changes:
        minutes = changes["reminder"]
        require(type(minutes) is int and minutes in (-1, 0, 5, 10, 15, 30, 60))
        body["reminders"] = (
            {"useDefault": True}
            if minutes < 0
            else {
                "useDefault": False,
                "overrides": [{"method": "popup", "minutes": minutes}]
                if minutes
                else [],
            }
        )
    if "notes" in changes:
        require(
            not re.search(r"<[a-zA-Z/][^>]*>", source.get("description") or ""),
            "Open the original to preserve formatted notes.",
        )
        # Google descriptions may contain HTML. Typed notes are always text.
        body["description"] = html.escape(
            text_value(changes["notes"], 32000), quote=False
        ).replace("\n", "<br>")
    if "busy" in changes:
        require(type(changes["busy"]) is bool)
        body["transparency"] = "opaque" if changes["busy"] else "transparent"
    if "visibility" in changes:
        require(changes["visibility"] in ("private", "default"))
        body["visibility"] = changes["visibility"]
    if "when" in changes:
        when = changes["when"]
        require(
            isinstance(when, dict)
            and set(when) == {"start", "end", "day"}
            and type(when["day"]) is bool
        )
        try:
            event_zone = ZoneInfo(text_value(changes.get("event_zone", zone.key), 150))
        except (ValueError, ZoneInfoNotFoundError):
            raise Invalid("Choose a valid event time zone.") from None
        require(not when["day"] or "event_zone" not in changes)
        a, b = (local_instant(when[k], event_zone) for k in ("start", "end"))
        require(b > a, "The end must be after the start.")
        today = datetime.fromtimestamp(now, zone).date()
        limit = today + timedelta(days=30)

        def check_range(start, end):
            require(
                today <= start.astimezone(zone).date() < limit
                and (
                    end.astimezone(zone).date() < limit
                    or (
                        end.astimezone(zone).date() == limit
                        and end.astimezone(zone).time() == datetime.min.time()
                    )
                ),
                "All occurrences must fit in the next 30 days.",
            )

        check_range(a, b)
        for k, t in (("start", a), ("end", b)):
            if when["day"]:
                require(t.hour == 0 and t.minute == 0)
                body[k] = {"date": t.date().isoformat()}
            else:
                body[k] = {"dateTime": t.isoformat(), "timeZone": event_zone.key}
        if "weekly" in changes or "repeat" in changes:
            require(not source.get("recurringEventId") and not source.get("recurrence"))
            if "weekly" in changes:
                require(create and "repeat" not in changes)
                repeat = {"frequency": "weekly", "count": changes["weekly"]}
            else:
                repeat = changes["repeat"]
            require(isinstance(repeat, dict) and set(repeat) == {"frequency", "count"})
            frequency = repeat["frequency"]
            count = repeat["count"]
            require(
                frequency in ("daily", "weekly")
                and type(count) is int
                and 2 <= count <= 30
            )
            step = timedelta(days=7 if frequency == "weekly" else 1)
            require(b <= a + step, "Occurrences overlap.")
            for n in range(1, count):
                later_start, later_end = (
                    local_instant(
                        (instant + n * step).strftime("%Y-%m-%d %H:%M"), event_zone
                    )
                    for instant in (a, b)
                )
                check_range(later_start, later_end)
            body["recurrence"] = [f"RRULE:FREQ={frequency.upper()};COUNT={count}"]
    else:
        require(not {"repeat", "weekly", "event_zone"}.intersection(changes))
    if "conference" in changes:
        require(
            changes["conference"] is True
            and not source.get("conferenceData")
            and not source.get("hangoutLink"),
            "Open the original to manage an existing call.",
        )
    require(not create or "guests" not in changes)
    if source.get("recurringEventId") and "start" in body:
        require(
            ("date" in source["start"]) == ("date" in body["start"]),
            "Keep the original time format for this occurrence.",
        )
    return body


def guests(address, emails):
    require(
        isinstance(emails, list) and len(emails) <= 200,
        "Use at most 200 guest addresses.",
    )
    seen = {address.casefold()}
    result = []
    for email in emails:
        email = text_value(email, 254)
        require(
            re.fullmatch(r"[^@\s<>;,]+@[^@\s<>;,]+\.[^@\s<>;,]+", email)
            and email.casefold() not in seen,
            "Check guest addresses. Exclude yourself and remove duplicates.",
        )
        seen.add(email.casefold())
        result.append({"email": email})
    return result


def status(exc):
    return getattr(getattr(exc, "resp", None), "status", None)


def inspect(service, eid):
    event = (
        service.events().get(calendarId="primary", eventId=eid).execute(num_retries=0)
    )
    require(
        event.get("id") == eid
        and event.get("status") != "cancelled"
        and event.get("etag"),
        STALE,
    )
    return event


def matches(row, body, address, guard, zone):
    if row.get("status") == "cancelled" or not row.get("etag"):
        return False
    if body.get("attendeesOmitted"):
        mine = [g for g in row.get("attendees", []) if g.get("self")]
        return (
            len(mine) == 1
            and mine[0].get("email", "").casefold() == address.casefold()
            and mine[0].get("responseStatus") == body["attendees"][0]["responseStatus"]
        )
    if not row.get("organizer", {}).get("self"):
        return False
    if "start" in body and (
        ("date" in row["start"]) != ("date" in body["start"])
        or guard.g.period(row, zone) != guard.g.period(body, zone)
    ):
        return False
    if "attendees" in body:
        expected = {
            x["email"].casefold() for x in body["attendees"] if not x.get("self")
        }
        actual = {
            x.get("email", "").casefold()
            for x in row.get("attendees", [])
            if not x.get("self")
        }
        if expected != actual or row.get("attendeesOmitted"):
            return False
        received = {x["email"].casefold(): x for x in row.get("attendees", [])}
        for person in body["attendees"]:
            guest = received.get(person["email"].casefold(), {})
            for field in (
                "optional",
                "resource",
                "additionalGuests",
                "comment",
                "responseStatus",
            ):
                if field in person and person[field] != guest.get(field):
                    return False
    if "conferenceData" in body:
        conference = row.get("conferenceData") or {}
        created = conference.get("createRequest") or {}
        if (
            created.get("requestId")
            != body["conferenceData"]["createRequest"]["requestId"]
            or (created.get("status") or {}).get("statusCode") != "success"
            or not any(
                entry.get("entryPointType") == "video"
                and guard._owner_link(entry.get("uri"))
                for entry in conference.get("entryPoints", [])
            )
        ):
            return False
    defaults = {
        "location": "",
        "description": "",
        "visibility": "default",
        "transparency": "opaque",
    }
    return all(
        row.get(k, defaults.get(k)) == v
        for k, v in body.items()
        if k not in ("start", "end", "attendees", "id", "conferenceData")
    )


def perform(service, cfg, index, zone, now, request, guard):
    """Re-read the exact occurrence, patch only intended fields and check the result."""
    mode = request["mode"]
    address = cfg["emails"][index]
    require(
        request.get("account") == address
        and index in cfg["routing"]["enabled"]
        and address
    )
    require(
        request.get("zone") == zone.key,
        "Your calendar time zone changed. Refresh before saving.",
    )
    base = {"mode", "account", "zone", "notify"}
    require(type(request["notify"]) is bool)
    common = {
        "calendarId": "primary",
        "supportsAttachments": True,
        "conferenceDataVersion": 1,
    }
    original = {}
    if mode == "create":
        require(set(request) == base | {"nonce", "changes", "guests"})
        nonce = request["nonce"]
        require(isinstance(nonce, str) and re.fullmatch("[0-9a-f]{32}", nonce))
        eid = "ec" + guard.g.marker_mac(cfg["key"], "owner-create-v1", address, nonce)
        body = fields(request["changes"], zone, True, {}, now)
        people = guests(address, request["guests"])
        require(
            bool(people) == request["notify"],
            "Check notification recipients before saving.",
        )
        if people:
            body["attendees"] = people
        body["id"] = eid
    else:
        require(mode in ("respond", "edit", "cancel"))
        require(
            set(request)
            == base | {"event", "proof", "response" if mode == "respond" else "changes"}
        )
        eid = request["event"]
        require(
            isinstance(eid, str)
            and re.fullmatch("[A-Za-z0-9_.-]{1,1024}", eid)
            and eid not in (".", "..")
        )
        try:
            original = inspect(service, eid)
        except Invalid:
            raise
        except PROVIDER_ERRORS as exc:
            if status(exc) in (404, 410):
                raise Invalid(STALE) from None
            raise Invalid(
                "Could not check the current event. No change was sent."
            ) from None
        current = guard.owner_controls(original, cfg, index, zone)
        require(
            current
            and current["kind"] == ("edit" if mode == "cancel" else mode)
            and isinstance(request["proof"], str)
            and hmac.compare_digest(current["proof"], request["proof"]),
            STALE,
        )
        start, end = guard.g.period(original, zone)
        today = datetime.fromtimestamp(now, zone).date()
        require(
            today
            <= datetime.fromtimestamp(start, zone).date()
            < today + timedelta(days=30)
            and end > now
            and datetime.fromtimestamp(end - 1, zone).date()
            < today + timedelta(days=30),
            "Only occurrences in the next 30 days can be changed here.",
        )
        if mode == "respond":
            answer = request["response"]
            require(
                answer in ("accepted", "tentative", "declined") and request["notify"]
            )
            me = next(x for x in original["attendees"] if x.get("self"))
            if me.get("responseStatus") == answer:
                return {"state": "saved", "mode": mode}
            body = {
                "attendeesOmitted": True,
                "attendees": [{"email": me["email"], "responseStatus": answer}],
            }
        elif mode == "cancel":
            require(
                request["changes"] == {"confirm": True}
                and request["changes"]["confirm"] is True
            )
            require(current["shared"] == request["notify"], STALE)
            body = {"status": "cancelled"}
        else:
            changes = request["changes"]
            body = fields(changes, zone, False, original, now)
            if "guests" in changes:
                proposed = guests(address, changes["guests"])
                existing = original.get("attendees", [])
                mine = [g for g in existing if g.get("self")]
                others = {
                    g["email"].casefold(): g for g in existing if not g.get("self")
                }
                require(len(mine) <= 1 and len(others) + len(mine) == len(existing))
                require(all(g["email"].casefold() == address.casefold() for g in mine))
                # PATCH replaces the attendees array. Preserve every retained response,
                # resource and optional flag from the fresh, version-checked record.
                body["attendees"] = mine + [
                    others.get(g["email"].casefold(), g) for g in proposed
                ]
            require(
                (current["shared"] or bool(changes.get("guests"))) == request["notify"],
                STALE,
            )
    if mode in ("create", "edit") and request["changes"].get("conference"):
        try:
            calendar = (
                service.calendarList().get(calendarId="primary").execute(num_retries=0)
            )
        except PROVIDER_ERRORS:
            raise Invalid("Cannot verify meeting access. No change was sent.") from None
        require(
            calendar.get("id") == address
            and calendar.get("primary") is True
            and calendar.get("accessRole") == "owner"
            and "hangoutsMeet"
            in (calendar.get("conferenceProperties") or {}).get(
                "allowedConferenceSolutionTypes", []
            ),
            "This calendar has not confirmed Google Meet access. Paste a meeting link or use the original calendar.",
        )
        identifier = guard.g.marker_mac(
            cfg["key"], "owner-meeting-v1", address, eid, original.get("etag", "new")
        )
        body["conferenceData"] = {
            "createRequest": {
                "requestId": identifier,
                "conferenceSolutionKey": {"type": "hangoutsMeet"},
            }
        }
    if mode != "respond":
        require(
            guard.g.provenance(dict(original, **body)) == "original",
            "This resembles an automated reservation. Give the original a distinct title and remove any copied sync markers.",
        )
    common["sendUpdates"] = "all" if request["notify"] else "none"
    if mode == "create":
        call = service.events().insert(**common, body=body)
    else:
        call = service.events().patch(**common, eventId=eid, body=body)
        call.headers["If-Match"] = original["etag"]
    try:
        call.execute(num_retries=0)
    except PROVIDER_ERRORS as exc:
        code = status(exc)
        if code in (404, 410, 412):
            raise Invalid(STALE) from None
        if code in (400, 401, 403, 422):
            raise Invalid(
                "Google rejected the change. Check the account, access and event details."
            ) from None
        # Timeouts and duplicate insert IDs can follow a committed write.
        # Never submit another write. Resolve only by reading the same ID.
    try:
        if mode == "cancel":
            saved = (
                service.events()
                .get(calendarId="primary", eventId=eid)
                .execute(num_retries=0)
            )
            if saved.get("id") == eid and saved.get("status") == "cancelled":
                return {"state": "saved", "mode": mode}
            return {"state": "uncertain", "error": UNCERTAIN}
        saved = inspect(service, eid)
        preserved = all(
            saved.get(k) == original.get(k)
            for k in (
                "attachments",
                "conferenceData",
                "description",
                "recurringEventId",
                "originalStartTime",
            )
            if k not in body and k in original
        )
        if (
            preserved
            and saved.get("etag") != original.get("etag")
            and saved.get("organizer", {}).get("email", "").casefold()
            == (original.get("organizer", {}).get("email") or address).casefold()
            and matches(saved, body, address, guard, zone)
        ):
            return {"state": "saved", "mode": mode}
    except (*PROVIDER_ERRORS, Invalid, KeyError, TypeError):
        return {"state": "uncertain", "error": UNCERTAIN}
    return {"state": "uncertain", "error": UNCERTAIN}


def private(path):
    info = path.lstat()
    require(
        path.resolve() == path
        and info.st_uid == os.getuid()
        and not info.st_mode & 0o077
    )
    return path


def runtime():
    root = private(
        Path.home()
        / "Library/Application Support/org.Synthesis-Work.Calendar-Sync/paired-live"
    )
    local = json.loads(private(root / "local.json").read_bytes())
    manifest = json.loads(private(root / "hashes.json").read_bytes())
    require(
        local["modules"] == manifest["modules"]
        and local["bridgeHash"] == manifest["bridgeHash"]
    )
    required = {
        "paired.py",
        "paired_settings.py",
        "paired_guard.py",
        "paired_login.py",
        "google_mesh.py",
        "google_source.py",
        "google_direction.py",
    }
    require(required <= local["modules"].keys())
    for name in required:
        require(
            hashlib.sha256(private(root / name).read_bytes()).hexdigest()
            == local["modules"][name]
        )
    bridge = private(root / "bin/synthesis-calendar-sync")
    require(hashlib.sha256(bridge.read_bytes()).hexdigest() == local["bridgeHash"])
    sys.path.insert(0, str(root))
    import paired

    require(paired.ROOT == root and Path(paired.__file__) == root / "paired.py")
    return paired, local


def submit(worker, local, request):
    snapshot = worker.Bridge(local).call("inspect")
    jobs = snapshot["jobs"]
    require(jobs and jobs["home"] == local["home"] and jobs.get("active"))
    journal = jobs["journal"]
    if "routing" in journal["policy"]:
        local = worker.settings.binding(worker.ROOT, local, journal["policy"])
    cfg, states, zone = worker.bind(journal, local)
    account = request["account"]
    require(account and account in cfg["emails"])
    index = cfg["emails"].index(account)
    require(index in cfg["routing"]["enabled"])
    if request["mode"] != "create":
        require(
            all(
                item["id"] != request["event"]
                for item in states[index]["owned"].values()
            ),
            "Reservations are managed by sync.",
        )
    service = worker.connect(dict(local, accounts=[account]), zone)[0]
    return perform(service, cfg, index, zone, snapshot["now"], request, worker.guard)


def main():
    global PROVIDER_ERRORS
    from google.auth.exceptions import GoogleAuthError
    from googleapiclient.errors import Error
    from httplib2 import HttpLib2Error

    PROVIDER_ERRORS += (GoogleAuthError, Error, HttpLib2Error)
    logging.disable(logging.CRITICAL)
    try:
        data = sys.stdin.buffer.read(120001)
        require(len(data) <= 120000, "This event is too large for the editor.")
        request = json.loads(data)
        worker, local = runtime()
        if request == {"mode": "check-install"}:
            return {"state": "ready"}
        return submit(worker, local, request)
    except Invalid as error:
        return {
            "state": "conflict" if str(error) == STALE else "invalid",
            "error": str(error),
        }
    except (*PROVIDER_ERRORS, KeyError, TypeError, ImportError):
        return {
            "state": "invalid",
            "error": "Could not verify the connected calendar. Check Sync health and refresh.",
        }


if __name__ == "__main__":
    print(json.dumps(main()))
