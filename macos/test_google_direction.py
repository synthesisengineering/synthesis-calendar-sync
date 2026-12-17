"""Exercise the Google Calendar direction without a connection or user profile."""

import unittest
from copy import deepcopy
from unittest.mock import patch
from zoneinfo import ZoneInfo

import google_direction as g

ZONE = ZoneInfo("America/New_York")
NOW = g.timestamp("2027-03-15T12:00:00Z")
START = NOW + 86400
WORK = "work@example.invalid"


def event(eid, start, end, **more):
    return {
        "id": eid,
        "etag": "initial",
        "summary": "Original",
        "start": {"dateTime": g.stamp(START + 60 * start)},
        "end": {"dateTime": g.stamp(START + 60 * end)},
        "status": "confirmed",
        **more,
    }


class Request:
    def __init__(self, callback):
        self.callback = callback
        self.headers = {}

    def execute(self, **kw):
        return self.callback(self.headers)


class Calendar:
    def __init__(self, *items):
        self.items = {x["id"]: x for x in items}
        self.writes = []
        self.interrupt = False

    def events(self):
        return self

    def freebusy(self):
        return self

    def list(self, **args):
        lo, hi = g.timestamp(args["timeMin"]), g.timestamp(args["timeMax"])
        items = [
            x
            for x in self.items.values()
            if g.period(x, ZONE)[0] < hi and g.period(x, ZONE)[1] > lo
        ]
        return Request(lambda _: {"items": deepcopy(items)})

    def query(self, body):
        lo, hi = g.timestamp(body["timeMin"]), g.timestamp(body["timeMax"])
        busy = [
            {"start": g.stamp(max(a, lo)), "end": g.stamp(min(b, hi))}
            for x in self.items.values()
            if g.opaque(x)
            for a, b in [g.period(x, ZONE)]
            if a < hi and b > lo
        ]
        return Request(lambda _: {**body, "calendars": {"primary": {"busy": busy}}})

    def get(self, eventId, **kw):
        def read(_):
            return deepcopy(self.items.get(eventId, {"status": "cancelled"}))

        return Request(read)

    def insert(self, body, calendarId, sendUpdates):
        def put(_):
            if (
                sendUpdates != "none"
                or calendarId != "primary"
                or body["id"] in self.items
            ):
                raise AssertionError("unexpected create")
            self.items[body["id"]] = {
                **body,
                "etag": "new",
                "creator": {"email": WORK},
                "organizer": {"email": WORK},
                "status": "confirmed",
            }
            self.writes.append("create")
            if self.interrupt:
                raise TimeoutError

        return Request(put)

    def patch(self, eventId, body, **kw):
        def apply(headers):
            if headers["If-Match"] != self.items[eventId]["etag"]:
                raise AssertionError("stale update")
            self.items[eventId].update(**body, etag="moved")
            self.writes.append("move")

        return Request(apply)

    def delete(self, eventId, **kw):
        def remove(headers):
            if headers["If-Match"] != self.items[eventId]["etag"]:
                raise AssertionError("stale removal")
            self.items.pop(eventId)
            self.writes.append("retire")

        return Request(remove)


class DirectionTests(unittest.TestCase):
    def setUp(self):
        self.state = {
            "enabled": False,
            "source": "personal@example.invalid",
            "destination": WORK,
            "key": "ab" * 32,
            "absent": {},
            "generation": {},
            "owned": {},
        }
        self.src = Calendar(
            event("a", 0, 30),
            event("b", 30, 90),
            event("c", 20, 50),
            event(
                "d",
                120,
                180,
                description='Event blocked with <a href="https://www.notion.com/product/calendar?source=blockedEvent">Notion Calendar</a>',
            ),
            event("free", 145, 210, transparency="transparent"),
        )
        self.dst = Calendar(event("prior", 15, 25), event("prior2", 15, 25))
        self.enterContext(patch.object(g, "save"))

    def apply(self, action, digest=None, elapsed=0):
        return g.reconcile(
            self.state, self.src, self.dst, ZONE, NOW + elapsed, action, digest
        )

    def test_gaps_and_replay(self):
        review = self.apply("preview")
        self.assertEqual(
            (review["minutes"], review["incoming"], review["originals"]), (80, 1, 3)
        )
        self.assertEqual(self.dst.writes, [])
        done = self.apply("enable", review["digest"])
        self.assertEqual((done["minutes"], done["creates"], done["owned"]), (0, 0, 4))
        self.apply("sync")
        self.assertEqual(self.dst.writes, ["create"] * 4)
        self.assertEqual(self.src.writes, [])
        for rec in self.state["owned"].values():
            block = self.dst.items[rec["id"]]
            self.assertEqual(
                (block["summary"], block["visibility"]), ("Busy", "private")
            )
            self.assertFalse({"description", "location", "attendees"} & block.keys())
            self.assertNotIn("personal", str(block))

    def test_partial_success_readback(self):
        digest = self.apply("preview")["digest"]
        self.dst.interrupt = True
        with self.assertRaises(TimeoutError):
            self.apply("first", digest)
        self.assertTrue(self.state["pending"])
        self.assertEqual(self.apply("preview")["owned"], 1)
        self.assertEqual(self.dst.writes, ["create"])

    def test_new_coverage_invalidates_plan(self):
        digest = self.apply("preview")["digest"]
        self.dst.items["new"] = event("new", 0, 15)
        with self.assertRaises(g.Halt):
            self.apply("enable", digest)
        self.assertEqual(self.dst.writes, [])

    def test_detect_return_and_withdraw_only_first(self):
        self.apply("first", self.apply("preview")["digest"])
        first = self.apply("preview")
        self.src.items["back"] = event("back", 0, 15, summary="Busy")
        self.assertEqual(self.apply("preview")["echoed"], 1)
        with self.assertRaises(g.Halt):
            self.apply("enable", first["digest"])
        with self.assertRaises(g.Halt):
            self.apply("withdraw-first", "prior")
        rec = next(iter(self.state["owned"].values()))
        self.apply("withdraw-first", rec["id"])
        self.assertEqual(self.dst.writes, ["create", "retire"])
        self.assertEqual(set(self.dst.items), {"prior", "prior2"})

    def test_withdrawal_invalidates_the_pretrial_digest(self):
        digest = self.apply("preview")["digest"]
        first = self.apply("first", digest)
        self.assertNotIn("digest", first)
        eid = next(iter(self.state["owned"].values()))["id"]
        self.apply("withdraw-first", eid)
        self.assertNotEqual(self.apply("preview")["digest"], digest)
        with self.assertRaises(g.Halt):
            self.apply("enable", digest)
        self.assertEqual(self.dst.writes, ["create", "retire"])

    def test_manual_edit_stops_replacement(self):
        self.apply("first", self.apply("preview")["digest"])
        eid = next(iter(self.state["owned"].values()))["id"]
        self.dst.items[eid]["etag"] = "someone-else"
        with self.assertRaises(g.Halt):
            self.apply("withdraw-first", eid)
        self.assertIn(eid, self.dst.items)

    def test_move_and_confirmed_cancellation(self):
        self.src = Calendar(
            event("a", 60, 90), event("free", 130, 240, transparency="transparent")
        )
        self.apply("enable", self.apply("preview")["digest"])
        self.src.items["a"] = event("a", 70, 100)
        self.apply("sync")
        self.src.items.pop("a")
        self.apply("sync")
        self.apply("sync", elapsed=599)
        self.assertEqual(self.dst.writes, ["create", "move"])
        self.apply("sync", elapsed=600)
        self.assertEqual(self.dst.writes, ["create", "move", "retire"])
        self.assertEqual(set(self.dst.items), {"prior", "prior2"})

    def test_half_open_and_multiple_existing_blocks(self):
        self.assertEqual(
            list(
                g.missing((2, 12), g.union([(1, 4), (1, 4), (3, 6), (7, 9), (12, 13)]))
            ),
            [(6, 7), (9, 12)],
        )
        self.assertTrue(
            g.placeholder({"description": "Event blocked with Notion Calendar."})
        )
        self.assertFalse(g.placeholder({"summary": "Use Notion Calendar"}))


if __name__ == "__main__":
    unittest.main()
