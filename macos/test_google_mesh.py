"""Two-stage Google takeover using disposable calendars."""

import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import google_direction as g
import google_mesh as mesh
from test_google_direction import NOW, START, ZONE, Calendar, event


class Batch:
    def __init__(self):
        self.requests = []

    def add(self, item):
        self.requests.append(item)

    def execute(self):
        for r in self.requests:
            r.execute()


class Account(Calendar):
    def __init__(self, name, *rows):
        super().__init__(*rows)
        self.name = name + "@example.invalid"

    def insert(self, body, calendarId, sendUpdates):
        request = super().insert(body, calendarId, sendUpdates)
        old = request.callback

        def insert(headers):
            old(headers)
            row = self.items[body["id"]]
            row["creator"] = row["organizer"] = {"email": self.name}

        request.callback = insert
        return request

    def new_batch_http_request(self):
        return Batch()


def block(eid, a, b):
    return event(
        eid, a, b, summary="Busy", description="Event blocked with Notion Calendar."
    )


class RemainingSlots(unittest.TestCase):
    def test_history_does_not_change_when_split_numbers_shift(self):
        rec = {"a.0": {"span": [0, 405]}, "a.1": {"span": [615, 765]}}
        for current in (540, 570, 615, 640):
            for plan in (
                {"a.0": (0, 540), "a.1": (615, 765)},
                {"a.0": (615, 765)},
                {"a.0": (0, 765)} if current >= 615 else {"a.0": (615, 765)},
            ):
                self.assertEqual(
                    mesh.remaining_slots(plan, rec, set(), current), {"a.1": (615, 765)}
                )

    def test_distinct_future_fragment_never_reuses_an_expired_receipt(self):
        prior = {"a.0": {"span": [0, 405]}, "a.1": {"span": [615, 765]}}
        first = mesh.remaining_slots(
            {"a.0": (0, 585), "a.1": (615, 765)}, prior, set(), 555
        )
        self.assertEqual(first, {"a.2": (555, 585), "a.1": (615, 765)})
        prior["a.2"] = {"span": [555, 585]}
        again = mesh.remaining_slots(
            {"a.0": (0, 585), "a.1": (615, 765)}, prior, set(), 562
        )
        self.assertEqual(first, again)
        self.assertFalse(mesh.remaining_slots({"a.0": (0, 405)}, prior, set(), 405))

    def test_early_end_and_later_piece_do_not_move_an_active_start(self):
        prior = {"a.0": {"span": [200, 405]}, "a.1": {"span": [615, 765]}}
        self.assertEqual(
            mesh.remaining_slots(
                {"a.0": (0, 375), "a.1": (615, 765)}, prior, set(), 305
            ),
            {"a.0": (200, 375), "a.1": (615, 765)},
        )


class Transfer(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for k, path in [
            ("ROOT", root),
            ("CONFIG", root / "config"),
            ("BEFORE", root / "initial"),
        ]:
            self.enterContext(patch.object(mesh, k, path))
        self.enterContext(patch.object(g, "workspace"))
        self.enterContext(patch.object(g, "private"))
        self.personal = Account("a", event("personal", 0, 20), block("back", 10, 30))
        self.work = Account(
            "b", event("work", 10, 30), block("legacy", 0, 5), block("legacy2", 0, 5)
        )
        self.third = Account(
            "c", block("special", 60, 90), block("old", 0, 20), block("old2", 10, 30)
        )
        self.services = [self.personal, self.work, self.third]
        self.enterContext(
            patch.object(
                g,
                "api",
                side_effect=lambda email, *a: next(
                    c for c in self.services if c.name == email
                ),
            )
        )
        config = {
            "emails": [c.name for c in self.services],
            "key": "ab" * 32,
            "zone": ZONE.key,
            "protected": [],
            "stage": 0,
            "approval": "one",
            "paused": False,
        }
        self.config = config
        rows = mesh.read_window(self.services, ZONE, NOW)
        config["protected"] = [
            [START + 3600, START + 5400, mesh.token(config, 2, "special")]
        ]
        g.atomic(mesh.CONFIG, config)
        g.atomic(mesh.BEFORE, mesh.baseline(rows, config, ZONE, NOW))
        for i, service in enumerate(self.services):
            g.atomic(
                mesh.ledger(i),
                {
                    "destination": service.name,
                    "key": mesh.token(config, i, "writer"),
                    "generation": {},
                    "absent": {},
                    "owned": {},
                    "pending": None,
                },
            )

    def run_group(self, action, approval=None):
        return mesh.run(SimpleNamespace(action=action, approve=approval), NOW)

    def test_two_stages_then_idempotent(self):
        with self.assertRaises(g.Halt):
            self.run_group("pair", "one")
        stage = self.run_group("third", "one")
        self.assertEqual(stage["review"]["protected"]["same_ids"], 1)
        self.assertEqual([s.writes for s in self.services], [[], [], []])
        self.assertEqual(stage["review"]["work"]["minutes"], 5)
        self.run_group("pair", stage["approval"])
        self.assertEqual(self.work.writes, ["create"])
        report = self.run_group("sync")
        self.assertTrue(all(v == [0, 0, 0] for v in report["changes"].values()))
        self.assertEqual(self.personal.writes, [])
        self.assertEqual(self.third.writes, [])

    def test_removed_blocks_and_unmatched_protection(self):
        self.third.items.clear()
        stage = self.run_group("third", "one")
        self.assertEqual(
            stage["review"]["protected"], {"count": 1, "same_ids": 0, "covered_once": 1}
        )
        self.assertEqual(self.third.writes, ["create"] * 3)
        self.personal.items.pop("back")
        self.work.items.pop("legacy")
        self.work.items.pop("legacy2")
        r = self.run_group("pair", stage["approval"])
        for name in mesh.LABELS:
            self.assertEqual(r["review"][name]["owned_overlap_seconds"], 0)
            self.assertEqual(r["review"][name]["lost_minutes"], 0)
        self.assertEqual([len(c.writes) for c in self.services], [1, 1, 3])
        self.run_group("sync")
        self.assertEqual([len(c.writes) for c in self.services], [1, 1, 3])

    def test_third_never_reexports_blocks_or_occupied_minutes(self):
        self.config["thirdOutbound"] = True
        self.third.items["new"] = event("new", 180, 240)
        self.third.items["owned"] = event(
            "owned", 280, 315, extendedProperties={"private": {g.TAG: "tag"}}
        )
        view = mesh.read_window(self.services, ZONE, NOW)
        sources = mesh.originals(view, self.config, ZONE, NOW)
        self.assertEqual(len(sources[2]), 1)
        for i in (0, 1):
            want = mesh.relevant(self.config, sources, i, NOW)
            desired = g.plan(
                want, [(START, START + 100 * 60), (START + 180 * 60, START + 210 * 60)]
            )
            self.assertEqual(
                list(desired.values()), [(START + 210 * 60, START + 240 * 60)]
            )

    def test_no_forwarding_and_batched_gap_repair(self):
        for i in range(12):
            self.personal.items[str(i)] = event(str(i), 100 + i * 60, 130 + i * 60)
        self.third.items.pop("old")
        r = self.run_group("third", "one")
        self.assertEqual(len(self.third.writes), 13)
        self.run_group("pair", r["approval"])
        self.assertEqual(len(self.work.writes), 13)
        self.assertFalse(self.personal.writes)
        self.run_group("sync")
        self.assertEqual(len(self.third.writes), 13)
        data = json.loads(mesh.ledger(2).read_text())
        self.assertFalse(data.get("batch"))

    def test_destination_change_stops_with_no_replacement(self):
        self.third.items.clear()
        self.run_group("third", "one")
        next(iter(self.third.items.values()))["description"] = "User changed"
        with self.assertRaises(g.Halt):
            self.run_group("sync")
        self.assertEqual(len(self.third.writes), 3)

    def test_busy_through_horizon_is_complete(self):
        for c in self.services:
            c.items["boundary"] = event(
                "boundary",
                29 * 1440 - 240,
                29 * 1440 + 480,
                summary="Appointment" if c is self.work else "Busy",
            )
        initial = mesh.read_window(self.services, ZONE, NOW)
        g.atomic(mesh.BEFORE, mesh.baseline(initial, self.config, ZONE, NOW))
        report = self.run_group("audit")["review"]
        for k in mesh.LABELS:
            self.assertEqual(report[k]["lost_minutes"], 0)
        self.assertEqual(report["third"]["minutes"], 0)
        self.assertEqual(report["personal"]["minutes"], 0)

    def test_last_day_stops_at_first_unseen_busy_then_resumes(self):
        edge = 29 * 1440
        self.work.items["whole"] = event("whole", edge - 120, edge + 240)
        self.personal.items["late"] = event("late", edge + 15, edge + 30)
        stage = self.run_group("third", "one")
        self.run_group("pair", stage["approval"])
        held = [
            x
            for x in self.personal.items.values()
            if g.TAG in x.get("extendedProperties", {}).get("private", {})
        ]
        self.assertEqual(len(held), 1)
        stop = START + edge * 60
        self.assertEqual(g.period(held[0], ZONE), (stop - 7200, stop + 900))
        self.assertEqual(self.run_group("sync")["changes"]["personal"], [0, 0, 0])
        again = mesh.run(SimpleNamespace(action="sync"), NOW + 3600)
        self.assertEqual(again["changes"]["personal"], [1, 0, 0])
        self.assertEqual(again["review"]["personal"]["owned_overlap_seconds"], 0)

    def test_no_destination_gap_begins_beyond_horizon(self):
        self.assertEqual(mesh.fit_window({"late": (100, 120)}, {}, None, 100), {})

    def test_review_one_observed_copy_before_transfer(self):
        self.work.items["new"] = event("new", 180, 220)
        copy = block("new_copy", 180, 220)
        copy.update(created=g.stamp(NOW - 10), updated=g.stamp(NOW - 2))
        self.personal.items["new_copy"] = copy
        original = mesh.BEFORE.read_bytes()
        stage = self.run_group("third", "one")
        with self.assertRaisesRegex(g.Halt, "unexpected copy"):
            self.run_group("pair", stage["approval"])
        self.assertFalse(self.work.writes)
        a, b = g.period(copy, ZONE)
        pin = hashlib.sha256(f"new_copy|{a}|{b}".encode()).hexdigest()
        args = SimpleNamespace(action="pair", approve=stage["approval"], prior_copy=pin)
        copy["updated"] = g.stamp(NOW + 1)
        with self.assertRaisesRegex(g.Halt, "predate"):
            mesh.run(args, NOW)
        copy["updated"] = g.stamp(NOW - 1)
        self.personal.items["unexpected"] = block("unexpected", 230, 240)
        with self.assertRaisesRegex(g.Halt, "unexpected copy"):
            mesh.run(args, NOW)
        self.personal.items.pop("unexpected")
        self.assertEqual(mesh.run(args, NOW)["stage"], 2)
        self.assertEqual(mesh.BEFORE.read_bytes(), original)
        self.assertEqual(self.run_group("sync")["review"]["personal"]["new_legacy"], 0)
        self.assertFalse(self.personal.writes)

    def test_recurring_overlap_across_scan_boundary(self):
        self.config["at"] = NOW - 3600
        g.atomic(mesh.CONFIG, self.config)
        edge = 29 * 1440 - 30
        prior = {}
        for parent in ("one", "two"):
            old = block(parent, edge - 10080, edge - 10065)
            old["recurringEventId"] = parent
            self.work.items[parent] = old
            prior[mesh.token(self.config, 1, parent)] = [
                old["start"],
                old["end"],
                ["RRULE:FREQ=WEEKLY"],
                None,
            ]
        g.atomic(mesh.ROOT / "prior-series.json", [{}, prior, {}])
        initial = mesh.read_window(self.services, ZONE, NOW - 3600)
        g.atomic(mesh.BEFORE, mesh.baseline(initial, self.config, ZONE, NOW - 3600))
        for parent in ("one", "two"):
            nxt = block("next" + parent, edge, edge + 15)
            nxt["recurringEventId"] = parent
            self.work.items[nxt["id"]] = nxt

        def report():
            return self.run_group("audit")["review"]["work"]

        self.assertEqual(report()["recurring_overlaps_outside_snapshot"], 1)
        self.assertEqual(report()["new_duplicate_count"], 0)
        self.work.items["extra"] = block("extra", edge, edge + 15)
        self.assertEqual(report()["new_duplicate_count"], 1)
        self.work.items.pop("extra")
        self.work.items["nextone"]["recurringEventId"] = "unknown"
        self.assertEqual(report()["new_duplicate_count"], 1)
        self.work.items["nextone"]["recurringEventId"] = "one"
        self.work.items.pop("two")
        self.assertEqual(report()["new_duplicate_count"], 1)

    def test_stop_on_return_even_for_partial_time_after_initial_window(self):
        edge = 29 * 1440 + 20
        self.config["at"] = NOW
        g.atomic(mesh.CONFIG, self.config)
        self.work.items["later"] = event("later", edge, edge + 60)
        self.personal.items["partial"] = event("partial", edge + 20, edge + 60)
        stage = self.run_group("third", "one")
        self.run_group("pair", stage["approval"])
        later = SimpleNamespace(action="sync")
        mesh.run(later, NOW + 7200)
        self.work.items["echo"] = block("echo", edge, edge + 20)
        self.personal.items["other"] = event("other", 60, 75)
        before = [list(cal.writes) for cal in self.services]
        report = mesh.run(SimpleNamespace(action="audit"), NOW + 7200)["review"]
        self.assertEqual(report["work"]["new_legacy"], 0)
        self.assertEqual(report["work"]["return_copies"], 1)
        with self.assertRaisesRegex(g.Halt, "copied a managed hold"):
            mesh.run(later, NOW + 7200)
        self.assertEqual(before, [cal.writes for cal in self.services])

    def test_old_series_at_rolling_edge_is_not_a_return(self):
        self.config["at"] = NOW
        edge = 29 * 1440 + 10
        old = block("prior", edge - 10080, edge - 10020)
        occurrence = block("later", edge, edge + 60)
        occurrence.update(
            recurringEventId="parent",
            originalStartTime=occurrence["start"],
            created=g.stamp(NOW - 200),
            updated=g.stamp(NOW - 100),
        )
        series = {
            mesh.token(self.config, 1, "parent"): [
                old["start"],
                old["end"],
                ["RRULE:FREQ=WEEKLY"],
                None,
            ]
        }
        owned = {"slot": {"span": list(g.period(occurrence, ZONE))}}
        states = [{"owned": {}}, {"owned": {}}, {"owned": owned}]

        def returns(item):
            return mesh.return_copies(
                {"later": item}, self.config, ZONE, NOW + 3600, {}, states, 1, series
            )

        self.assertFalse(returns(occurrence))
        for change in [
            {"recurringEventId": "different"},
            {"updated": g.stamp(NOW + 1)},
            {"created": None},
            {"originalStartTime": old["start"]},
            {"originalStartTime": occurrence["end"]},
            {"recurringEventId": None},
        ]:
            self.assertTrue(returns({**occurrence, **change}))

    def test_covered_pair_activation_writes_no_events(self):
        stage = self.run_group("third", "one")
        activate = SimpleNamespace(
            action="pair", approve=stage["approval"], require_covered=True
        )
        with self.assertRaisesRegex(g.Halt, "coverage changed"):
            mesh.run(activate, NOW)
        self.assertEqual(mesh.load(mesh.CONFIG)["stage"], 1)
        self.assertFalse(any(c.writes for c in self.services))
        self.work.items["new"] = event("new", 5, 10)
        self.assertEqual(mesh.run(activate, NOW)["stage"], 2)
        self.assertFalse(any(c.writes for c in self.services))

    def test_inactive_pause_and_original_loss(self):
        self.assertTrue(self.run_group("sync")["waiting"])
        self.work.items.pop("work")
        with self.assertRaises(g.Halt):
            self.run_group("third", "one")
        self.run_group("pause")
        with self.assertRaises(g.Halt):
            self.run_group("third", "one")
        self.assertFalse(any(c.writes for c in self.services))


if __name__ == "__main__":
    unittest.main()
