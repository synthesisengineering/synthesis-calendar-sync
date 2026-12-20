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
