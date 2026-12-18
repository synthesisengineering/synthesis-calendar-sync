"""Loopback Google Calendar, Microsoft Graph and CalDAV fixtures for device handoff tests."""

import json
import re
import socket
import threading
from datetime import UTC, datetime, timedelta
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlsplit
from xml.sax.saxutils import escape

from google_documents import GoogleDocuments

DAY = (datetime.now(UTC).date() + timedelta(days=4)).isoformat()
OWNER = "desk@example.invalid"
PROP = "String {968abf35-1da6-47b7-b85a-d1d680e78564} Name SynthesisCalendarSyncKey"


def instant(hour, minute=0):
    return f"{DAY}T{hour:02d}:{minute:02d}:00Z"


def cloud_event(kind, key, title, begin, end, uid=None):
    google = kind == "google"
    return {
        "id": key,
        "summary" if google else "subject": title,
        "etag" if google else "@odata.etag": '"1"',
        "iCalUID" if google else "iCalUId": uid or key + "@fixture.invalid",
        "start": {"dateTime": begin, "timeZone": "UTC"},
        "end": {"dateTime": end, "timeZone": "UTC"},
    }


def ics(uid, title, start, end, notes=""):
    def stamp(v):
        return v.replace("-", "").replace(":", "")

    return "\r\n".join(
        [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//Disposable calendars//EN",
            "BEGIN:VEVENT",
            "UID:" + uid,
            "SUMMARY:" + title,
            "DTSTART:" + stamp(start),
            "DTEND:" + stamp(end),
            "DESCRIPTION:" + notes,
            "END:VEVENT",
            "END:VCALENDAR",
            "",
        ]
    )


def marker(event):
    if isinstance(event, str):
        match = re.search(r"^X-SYNTHESIS-CALENDAR-SYNC:([^\r\n]+)", event, re.MULTILINE)
        return match[1] if match else None
    props = event.get("singleValueExtendedProperties", [])
    return event.get("extendedProperties", {}).get("private", {}).get(
        "scsMirrorKey"
    ) or next((p["value"] for p in props if p["id"] == PROP), None)


class Calendars(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, port=0, handler=None):
        super().__init__(("127.0.0.1", port), handler or Handler)
        self.lock = threading.RLock()
        self.records = {"google": {}, "icloud": {}, "outlook": {}}
        self.history = []
        self.mutation_requests = []
        self.sequence = 0
        self.capture = None
        self.committed = threading.Event()
        self.release_response = threading.Event()
        self.delay_key = None
        self.delay_started = threading.Event()
        self.deliver = threading.Event()
        self.invisible = set()
        self.unavailable = set()
        self.documents = GoogleDocuments()
        self.cloud_original(
            "google",
            "focus",
            "Write the coast trail handbook",
            instant(15),
            instant(16, 30),
        )
        self.dav_original(
            "family", "School band instrument fitting", instant(14), instant(14, 45)
        )
        self.dav_original(
            "choir", "Community choir rehearsal", instant(19), instant(20)
        )
        self.cloud_original("outlook", "legacy", "Busy", instant(19), instant(20))
        self.records["outlook"]["legacy"]["bodyPreview"] = "https://calendar.notion.so/"
        self.cloud_original(
            "outlook", "independent", "Museum trustee meeting", instant(19), instant(20)
        )
        self.records["outlook"]["independent"]["attendees"] = [
            {"emailAddress": {"address": "guest@example.invalid"}}
        ]

    @property
    def root(self):
        return f"http://127.0.0.1:{self.server_port}"

    @property
    def apple_calendar(self):
        return self.root + "/icloud/calendars/family/"

    def cloud_original(self, provider, key, title, start, end):
        with self.lock:
            self.records[provider][key] = cloud_event(provider, key, title, start, end)
            if key == "focus":
                self.records[provider][key]["description"] = (
                    "Reserved individual focus time for uninterrupted writing. May book over."
                )

    def dav_original(self, key, title, start, end):
        with self.lock:
            self.sequence += 1
            notes = (
                "Take my child to a family appointment. Please ask before booking."
                if key == "family"
                else ""
            )
            self.records["icloud"][key + ".ics"] = (
                ics(key + "@fixture.invalid", title, start, end, notes),
                f'"v{self.sequence}"',
            )

    def audit(self):
        with self.lock:
            return {
                "events": {
                    kind: [
                        {
                            "id": ident,
                            "key": marker(event[0] if kind == "icloud" else event),
                            "data": event[0] if kind == "icloud" else event,
                        }
                        for ident, event in records.items()
                    ]
                    for kind, records in self.records.items()
                },
                "writes": list(self.history),
                "mutation_requests": list(self.mutation_requests),
            }


class Handler(BaseHTTPRequestHandler):
    server: Calendars

    def log_message(self, fmt, *args):
        pass

    def reply(self, status, obj=b"", mime="application/json", etag=None):
        if isinstance(obj, (dict, list)):
            obj = json.dumps(obj).encode()
        elif isinstance(obj, str):
            obj = obj.encode()
        self.send_response(status)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(obj)))
        if etag is not None:
            self.send_header("ETag", etag)
        self.end_headers()
        if obj:
            self.wfile.write(obj)

    def do_GET(self):
        self.handle_api()

    do_POST = do_PATCH = do_PUT = do_DELETE = do_REPORT = do_PROPFIND = do_GET

    def handle_api(self):
        address = urlsplit(self.path)
        parts = unquote(address.path).strip("/").split("/")
        method = self.command
        provider, path = parts[0], parts[1:]
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if method == "GET" and parts == ["audit"]:
            return self.reply(200, self.server.audit())
        if method == "GET" and parts == ["audit", "coordination"]:
            return self.reply(200, self.server.documents.audit())
        if parts[:2] in (["drive", "v3"], ["v1", "documents"]):
            return self.server.documents.serve(
                self, parts, parse_qs(address.query), body
            )
        if provider not in self.server.records:
            return self.reply(404)
        write = method in {"POST", "PATCH", "PUT", "DELETE"}
        if write:
            with self.server.lock:
                self.server.mutation_requests.append(
                    {
                        "provider": provider,
                        "device": self.headers.get("X-Fixture-Device"),
                        "method": method,
                    }
                )
        if provider in self.server.unavailable:
            return self.reply(503)
        if write and self.server.delay_key:
            with self.server.lock:
                record = self.server.records[provider].get(path[-1])
                current = record[0] if provider == "icloud" and record else record
                delayed = (
                    current is not None and marker(current) == self.server.delay_key
                )
                if delayed:
                    self.server.delay_key = None
            if delayed:
                self.server.delay_started.set()
                self.server.deliver.wait(45)
        with self.server.lock:
            previous = len(self.server.history)
            status, result, mime, etag = (
                self.dav(method, path, body)
                if provider == "icloud"
                else self.cloud(provider, method, path, parse_qs(address.query), body)
            )
            capture = (
                write
                and status < 300
                and self.server.capture == provider
                and len(self.server.history) > previous
            )
            if capture:
                self.server.capture = None
        if capture:
            # The resource and audit record exist. The client cannot record a receipt.
            self.server.committed.set()
            self.server.release_response.wait(45)
            try:
                self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            self.connection.close()
            return
        self.reply(status, result, mime, etag)

    def record(self, kind, ident, event, before):
        self.server.history.append(
            {
                "n": len(self.server.history) + 1,
                "provider": kind,
                "method": self.command,
                "device": self.headers.get("X-Fixture-Device"),
                "id": ident,
                "key": marker(event),
                "action": (
                    "remove"
                    if self.command == "DELETE"
                    else "update"
                    if before
                    else "create"
                ),
            }
        )

    def cloud(self, kind, method, path, query, body):
        def reply(value, code=200):
            return code, value, "application/json", None

        google = kind == "google"
        collection = (
            ["calendars", "studio", "events"]
            if google
            else ["me", "calendars", "office", "events"]
        )
        listing = ["users", "me", "calendarList"] if google else ["me", "calendars"]
        items = "items" if google else "value"
        rows = self.server.records[kind]
        if method == "GET":
            if path == listing:
                return reply(
                    {
                        items: (
                            [
                                {
                                    "id": "studio",
                                    "summary": "Studio",
                                    "accessRole": "owner",
                                }
                            ]
                            if google
                            else [
                                {
                                    "id": "office",
                                    "name": "Scheduling desk",
                                    "canEdit": True,
                                    "owner": {"address": OWNER},
                                }
                            ]
                        )
                    }
                )
            if google and path == listing + ["primary"]:
                return reply(
                    {"id": "studio-owner@example.invalid", "accessRole": "owner"}
                )
            if google and path == ["calendars", "studio", "acl"]:
                return reply(
                    {
                        "items": [
                            {"role": "owner", "scope": {"type": "user", "value": OWNER}}
                        ]
                    }
                )
            if not google and path == ["me"]:
                return reply({"mail": OWNER, "id": "fixture-owner"})
            if not google and path[-1:] == ["calendarPermissions"]:
                return reply({"value": []})
            if path == collection or (
                not google and path == collection[:-1] + ["calendarView"]
            ):
                result = [
                    v for v in rows.values() if marker(v) not in self.server.invisible
                ]
                search = query.get("privateExtendedProperty") or query.get("$filter")
                if search:
                    keys = re.findall(r"scs[12]-[a-f0-9]{24}-[a-f0-9]{32}", search[0])
                    result = [v for v in result if marker(v) in keys]
                return reply({items: result})
        if path[:-1] == collection:
            ident = path[-1]
            old = rows.get(ident)
            if old is None:
                return reply({}, 404)
            if method == "GET":
                return (
                    reply(old)
                    if marker(old) not in self.server.invisible
                    else reply({}, 404)
                )
            version = "etag" if google else "@odata.etag"
            if self.headers.get("If-Match") != old[version]:
                return reply({}, 412)
            if method == "PATCH":
                self.server.sequence += 1
                old.update(json.loads(body))
                old[version] = f'"v{self.server.sequence}"'
                self.record(kind, ident, old, True)
                return reply(old)
            if method == "DELETE":
                self.record(kind, ident, old, True)
                del rows[ident]
                return reply(b"", 204)
        if path == collection and method == "POST":
            self.server.sequence += 1
            event = json.loads(body)
            ident = event.get("id", f"outlook-item-{self.server.sequence}")
            if ident in rows:
                return reply({}, 409)
            event["id"] = ident
            event["etag" if google else "@odata.etag"] = f'"v{self.server.sequence}"'
            rows[ident] = event
            self.record(kind, ident, event, False)
            return reply(event, 201)
        return reply({}, 404)

    def dav(self, method, path, body):
        def multistatus(rows):
            xml = (
                '<D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">'
                + "".join(
                    f"<D:response><D:href>{escape(href)}</D:href><D:propstat><D:prop>{props}</D:prop>"
                    "<D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                    for href, props in rows
                )
                + "</D:multistatus>"
            )
            return 207, xml, "application/xml", None

        records = self.server.records["icloud"]
        base = "/icloud/calendars/family/"
        if method == "PROPFIND":
            if not path:
                return multistatus(
                    [
                        (
                            "/icloud/",
                            "<D:current-user-principal><D:href>/icloud/principal</D:href></D:current-user-principal>",
                        )
                    ]
                )
            if path == ["principal"]:
                return multistatus(
                    [
                        (
                            "/icloud/principal",
                            "<C:calendar-home-set><D:href>/icloud/calendars/</D:href></C:calendar-home-set>",
                        )
                    ]
                )
            details = (
                "<D:resourcetype><C:calendar/></D:resourcetype><D:displayname>Household</D:displayname>"
                "<D:current-user-privilege-set><D:privilege><D:all/></D:privilege></D:current-user-privilege-set>"
                "<C:calendar-timezone-id>UTC</C:calendar-timezone-id>"
            )
            return multistatus([(base, details)])
        if method == "REPORT" and path == ["calendars", "family"]:
            return multistatus(
                [
                    (
                        base + k,
                        f"<D:getetag>{etag}</D:getetag><C:calendar-data>{escape(value)}</C:calendar-data>",
                    )
                    for k, (value, etag) in records.items()
                    if marker(value) not in self.server.invisible
                ]
            )
        if len(path) != 3 or path[:2] != ["calendars", "family"]:
            return 404, b"", "text/plain", None
        ident = path[-1]
        old = records.get(ident)
        if method == "GET":
            return (
                (200, old[0], "text/calendar", old[1])
                if old and marker(old[0]) not in self.server.invisible
                else (404, b"", "text/plain", None)
            )
        if old and self.headers.get("If-Match") != old[1]:
            return 412, b"", "text/plain", None
        if method == "DELETE" and old:
            self.record("icloud", ident, old[0], True)
            del records[ident]
            return 204, b"", "text/plain", None
        if method == "PUT" and (old or self.headers.get("If-None-Match") == "*"):
            self.server.sequence += 1
            value, etag = body.decode(), f'"v{self.server.sequence}"'
            self.record("icloud", ident, value, bool(old))
            records[ident] = (value, etag)
            return 201, b"", "text/plain", etag
        return 404, b"", "text/plain", None
