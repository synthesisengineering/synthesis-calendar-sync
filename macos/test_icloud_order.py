"""Invented calendars. Model the paired helper's whole-plan overlap check."""

import unittest
from copy import deepcopy
from types import SimpleNamespace
from unittest.mock import patch

import google_direction as g
import paired as p


def span(n):
    return {"start": 1000 + n * 60, "end": 1000 + (n + 10) * 60, "day": False}


def receipt(key, n):
    return {"uid": p.pin(["test", key]), "local": "", "period": span(n)}


def overlaps(a, b):
    return a["start"] < b["end"] and b["start"] < a["end"]


class SharedCoverage(unittest.TestCase):
    """Adjacent commitments can still need every minute of a previous hold."""

    def setUp(self):
        self.prior = {"x": receipt("x", 20), "y": receipt("y", 30)}
        self.local = {"accounts": ["sample"]}
        self.journal = {
            "personal": {"receipts": self.prior},
            "policy": {"routing": {"directions": [[0, 1]], "kept": [[], []]}},
        }
        self.events = {"x": (0, 10), "d": (15, 25), "y": (25, 40), "e": (40, 50)}

    def plan(self):
        rows = []
        for key, (start, end) in self.events.items():
            period = dict(span(start), end=span(end)["start"])
            rows.append({"key": key, "uid": p.pin(key), "period": period})
        with patch.object(
            p,
            "source_rows",
            return_value={"rows": rows, "held": [], "count": len(rows)},
        ):
            output = p.cloud_input(self.local, self.journal, [({}, [])], None, 10)
        self.assertGreaterEqual(
            output["count"], len(output["rows"]) + len(output["held"])
        )
        return output["held"], {r["key"]: r["period"] for r in output["rows"]}

    def test_no_hole_or_overlap_when_other_sources_take_the_whole_slot(self):
        held, rows = self.plan()
        self.assertEqual(held, ["x"])
        self.assertEqual(rows["y"], span(30))
        self.assertEqual(rows["d"], dict(span(15), end=span(20)["start"]))
        self.assertEqual(rows["e"], span(40))
        (extra,) = set(rows) - {"y", "d", "e"}
        self.assertEqual(rows[extra], span(0))
        self.assertEqual(len(extra), 64)
        for key, period in rows.items():
            if key != "y":
                self.prior[key] = dict(receipt(key, 0), period=period)
        self.events = dict(reversed(list(self.events.items())))
        self.assertEqual(self.plan(), (held, rows))
        # When shared demand ends, do not duplicate the replacement.
        del self.events["d"]
        held, rows = self.plan()
        self.assertNotIn("x", held)
        self.assertEqual(rows[extra], span(0))
        self.assertNotIn("x", rows)

    def test_original_and_explicit_routes_share_the_same_coverage(self):
        expected = self.plan()
        del self.journal["policy"]["routing"]
        self.assertEqual(self.plan(), expected)

    def test_do_not_claim_a_gap_or_hide_a_corrupt_receipt(self):
        self.events["d"] = (15, 24)
        self.assertFalse(self.plan()[0])
        self.events["d"] = (15, 25)
        self.prior["x"]["missingSince"] = 1
        with self.assertRaises(g.Halt):
            self.plan()

    def test_split_keeps_both_uncovered_ends_and_a_break(self):
        self.events["d"] = (13, 25)
        self.events["y"] = (25, 40)
        self.events["e"] = (45, 55)
        held, rows = self.plan()
        self.assertEqual(held, ["x"])
        self.assertEqual(rows["d"]["start"], span(13)["start"])
        self.assertEqual(rows["d"]["end"], span(20)["start"])
        self.assertEqual(rows["y"]["start"], span(30)["start"])
        self.assertFalse(
            any(
                overlaps(v, dict(span(40), end=span(45)["start"]))
                for v in rows.values()
            )
        )


class Ordering(unittest.TestCase):
    def setUp(self):
        self.before = {"a": 25, "b": 45, "hold": 140}
        self.before.update({str(i): 200 + 20 * i for i in range(177)})
        self.owned = {k: receipt(k, n) for k, n in self.before.items()}
        self.desired = dict(self.before, a=5, b=20, c=40, d=70, e=90)
        del self.desired["hold"]
        self.personal = {"receipts": deepcopy(self.owned), "lastCount": 180}
        self.journal = {
            "policy": {"sourceName": "x", "destinationName": "y"},
            "personal": self.personal,
        }
        self.outside = []
        self.local = {"device": "home", "destination": "test", "accounts": []}
        self.args = (self.local, self.journal, [], SimpleNamespace(key="UTC"), 10)
        self.pending = None
        self.sent = []
        self.enterContext(patch.object(p, "cloud_input", self.project))
        self.enterContext(patch.object(p, "apple", self.read))

    def project(self, *_):
        rows = [
            {"key": k, "uid": k, "period": span(n)}
            for k, n in sorted(self.desired.items(), key=lambda r: r[1], reverse=True)
        ]
        return {"rows": rows, "count": len(rows) + 1, "held": ["hold"]}

    def read(self, local, data):
        self.assertEqual(data["receipts"], self.owned)
        self.assertIn("hold", data["held"])
        rows = {r["key"]: r for r in data["rows"]}
        self.assertEqual(set(rows) | set(data["held"]), set(self.desired) | {"hold"})
        self.assertFalse(set(rows).intersection(data["held"]))
        changes = []
        for key, row in rows.items():
            period = row["period"]
            old = self.owned.get(key)
            if old and old["period"] == period:
                continue
            if any(overlaps(period, x) for x in self.outside):
                raise g.Halt("outside reservation")
            if any(
                k != key and overlaps(period, x["period"])
                for k, x in self.owned.items()
            ):
                raise g.Halt("whole-plan overlap")
            changes.append(
                {
                    "target": 3,
                    "action": "move" if old else "create",
                    "slot": key,
                    "period": period,
                    "previous": old["uid"] if old else "",
                }
            )
        if "intent" in data:
            current = changes[0]
            self.assertEqual(current, self.pending)
            self.assertEqual(current, data["intent"])
            key = current["slot"]
            self.owned[key] = receipt(key, self.desired[key])
            self.sent.append(key)
        return {
            "destination": "test",
            "changes": changes,
            "receipts": deepcopy(self.owned),
            "verified": "intent" in data,
            "review": 0,
            "delayed": 0,
        }

    def call(self, op, **payload):
        if op == "issue":
            self.assertIsNone(self.pending)
            self.pending = payload["intent"]
            return {
                "status": {"role": "writer"},
                "jobs": {"pending": self.pending},
                "sequence": len(self.sent) + 1,
            }
        self.assertEqual(op, "confirm")
        self.assertIsNotNone(self.pending)
        self.assertEqual(self.owned, payload["journal"]["personal"]["receipts"])
        self.pending = None

    def apply(self, preview):
        return p.apple_work(*self.args, self, preview)

    def test_full_batch_then_zero_writes(self):
        preview = p.personal_preview(*self.args)
        batch = p.guard.mutations({}, preview, [None] * 3, 10)
        self.assertEqual(len(batch), 5)
        self.assertEqual([b[1] for b in batch].count("move"), 2)
        p.guard.preflight({}, batch, 10)
        with self.assertRaisesRegex(g.Halt, "rolling change limit"):
            p.guard.preflight({"safety": {"spend": [[1, 3, False]]}}, batch, 10)
        self.assertEqual(self.apply(preview), 5)
        self.assertEqual(sorted(self.sent), list("abcde"))
        self.assertLess(self.sent.index("a"), self.sent.index("b"))
        self.assertLess(self.sent.index("b"), self.sent.index("c"))
        self.assertEqual(183, len(self.owned))
        self.assertTrue(
            all(
                self.owned[k]["uid"] == receipt(k, n)["uid"]
                for k, n in self.before.items()
            )
        )
        self.assertEqual(self.owned["hold"], receipt("hold", 140))
        self.assertIsNone(self.pending)
        self.assertEqual(self.apply(p.personal_preview(*self.args)), 0)

    def test_cycle_is_never_attempted(self):
        self.desired.update(a=45, b=25, c=5)
        with self.assertRaises(g.Halt):
            p.personal_preview(*self.args)
        self.assertEqual(self.sent, [])

    def test_external_block_still_stops_helper(self):
        self.outside = [span(5)]
        with self.assertRaisesRegex(g.Halt, "outside reservation"):
            p.personal_preview(*self.args)
        self.assertEqual(self.sent, [])

    def test_changed_chain_before_first_permit(self):
        preview = p.personal_preview(*self.args)
        self.desired["c"] = 100
        with self.assertRaises(g.Halt):
            self.apply(preview)
        self.assertFalse(self.sent)
        self.assertIsNone(self.pending)

    def test_recompute_after_interruption(self):
        preview = p.personal_preview(*self.args)

        def change_after_confirmation(op, **payload):
            result = self.call(op, **payload)
            if op == "confirm":
                self.desired["c"] = 100
            return result

        with self.assertRaises(g.Halt):
            p.apple_work(
                *self.args, SimpleNamespace(call=change_after_confirmation), preview
            )
        self.assertEqual(len(self.sent), 1)
        self.assertNotIn("c", self.sent)
        self.assertIsNone(self.pending)
        so_far = len(self.sent)
        self.assertEqual(self.apply(p.personal_preview(*self.args)), 5 - so_far)
        self.assertEqual(self.apply(p.personal_preview(*self.args)), 0)

    def test_blocking_key_has_to_be_a_verified_move(self):
        def changed(local, data):
            out = self.read(local, data)
            for operation in out["changes"]:
                if operation["slot"] == "a":
                    operation["previous"] = p.pin("replaced")
            return out

        with (
            patch.object(p, "apple", changed),
            self.assertRaisesRegex(g.Halt, "not verified"),
        ):
            p.personal_preview(*self.args)
        self.assertFalse(self.sent)

    def test_duplicate_receipt_or_moving_into_held_time(self):
        for corrupt in (True, False):
            with self.subTest(corrupt=corrupt):
                if corrupt:
                    self.personal["receipts"]["a"]["uid"] = self.owned["b"]["uid"]
                else:
                    self.personal["receipts"] = deepcopy(self.owned)
                    self.desired["a"] = 140
                with self.assertRaises(g.Halt):
                    p.personal_preview(*self.args)
                self.assertFalse(self.sent)
