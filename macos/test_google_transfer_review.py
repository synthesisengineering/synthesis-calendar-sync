"""Controlled return copies on an invented pair. No calendar credentials."""

import unittest
from types import SimpleNamespace

import google_direction as g
import google_mesh as mesh
import google_transfer_review as review
import test_google_mesh as fixtures
from test_google_direction import NOW, ZONE


class Review(unittest.TestCase):
    def setUp(self):
        group = fixtures.Transfer()
        self.addCleanup(group.doCleanups)
        group.setUp()
        stage = group.run_group("third", "one")
        group.personal.items.pop("back")
        saved = mesh.load(mesh.CONFIG)
        group.run_group("pair", stage["approval"])
        # Reproduce the stop between writing the holds and confirming stage two.
        g.atomic(mesh.CONFIG, saved)
        self.work = group.work
        row = fixtures.block("echo", 20, 30)
        row.update(
            description="https://www.notion.com/product/calendar?source=blockedEvent",
            creator={"email": self.work.name},
            organizer={"email": self.work.name},
        )
        self.work.items["echo"] = row
        self.args = SimpleNamespace(
            trash=False,
            count=1,
            review=review.fingerprint(self.work.name, {"echo": row}, ZONE),
        )

    def test_preview_then_exact_cleanup_and_no_replay(self):
        old = review.versions(self.work.items)
        self.assertEqual(review.run(self.args, NOW)["trashed"], 0)
        self.assertEqual(review.versions(self.work.items), old)
        self.args.trash = True
        self.assertEqual(review.run(self.args, NOW)["trashed"], 1)
        old.pop("echo")
        self.assertEqual(review.versions(self.work.items), old)
        with self.assertRaises(g.Halt):
            review.run(self.args, NOW)
        self.assertEqual(mesh.load(mesh.CONFIG)["stage"], 1)

    def test_guard_changes_and_attendees(self):
        self.args.trash = True
        original = self.work.items["echo"]
        for change in (
            {"etag": "stale"},
            {"attendees": [{}]},
            {"recurrence": ["daily"]},
        ):
            self.work.items["echo"] = {**original, **change}
            with self.assertRaises(g.Halt):
                review.run(self.args, NOW)
            self.assertIn("echo", self.work.items)
        self.work.items["echo"] = original
        self.work.items.pop("work")
        with self.assertRaises(g.Halt):
            review.run(self.args, NOW)
        self.assertIn("echo", self.work.items)

    def test_stop_if_source_version_changes(self):
        self.args.trash = True
        old = self.work.delete

        def concurrent_edit(**kwargs):
            self.assertEqual(kwargs["sendUpdates"], "none")
            self.work.items["echo"]["etag"] = "edited"
            return old(**kwargs)

        self.work.delete = concurrent_edit
        with self.assertRaisesRegex(AssertionError, "stale removal"):
            review.run(self.args, NOW)
        self.assertIn("echo", self.work.items)
