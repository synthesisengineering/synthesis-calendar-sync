"""Synthetic inputs only. No account, network, calendar store or subprocess."""

import datetime as dt
import unittest

from google_source import digest, events, freebusy, review_stamp

start = dt.datetime(2027, 1, 1, tzinfo=dt.UTC)
end = start + dt.timedelta(days=30)
account = "person@example.org"


def stamp(hour):
    return start + dt.timedelta(hours=hour)


def response(*items):
    return (
        f"Found {len(items)} events from calendar 'primary' for {account}:\n"
        + "\n".join(items)
    )


def slot(uid, a, b, title="Workshop", memo=""):
    return (
        f'- "{title}" (Starts: {stamp(a).isoformat()} [UTC], Ends: {stamp(b).isoformat()} [UTC])\n'
        f"  Description: {memo}\n  ID: {uid} | Link: https://example.org/calendar/{uid}"
    )


class GoogleSourceTests(unittest.TestCase):
    def read(self, text, reviewed=None):
        return events(
            text,
            account,
            start,
            end,
            int(start.timestamp()),
            [(stamp(8).timestamp(), stamp(12).timestamp())],
            reviewed,
        )

    def accept(self, uid, row):
        key = digest("primary\0" + account + "\0" + uid)
        return {key: review_stamp(key, row[3:])}

    def test_review_matches_only_the_exact_occurrence(self):
        busy = slot("mirror", 8, 12, title="Busy", memo="Notion Calendar")
        item = slot("a", 8, 9)
        pins = self.accept("a", item) | self.accept("mirror", busy)
        x = self.read(response(busy, item), pins)
        self.assertEqual(
            (x["review"], x["copies"], len(x["applied"]), len(x["rows"])), (0, 1, 1, 1)
        )
        for changed in [
            slot("b", 8, 9),
            slot("a", 9, 10),
            slot("a", 8, 9, memo="Changed"),
        ]:
            x = self.read(response(busy, changed), pins)
            self.assertEqual((x["review"], x["applied"], x["rows"]), (1, [], []))
        free = slot("f", 12, 13)
        x = self.read(
            response(slot("mirror", 8, 14, title="Busy"), free), self.accept("f", free)
        )
        self.assertEqual((x["inactive"], x["applied"]), (1, []))

    def test_review_uses_only_missing_minutes(self):
        a, b, c = slot("a", 8, 10), slot("b", 9, 12), slot("c", 10, 11)
        pins = self.accept("a", a) | self.accept("b", b) | self.accept("c", c)
        x = self.read(response(c, a, b), pins)
        self.assertEqual(x, self.read(response(b, c, a), pins))
        self.assertEqual((x["review"], len(x["applied"]), x["covered"]), (0, 3, 1))
        self.assertEqual(
            [r["period"] for r in x["rows"]],
            [
                {
                    "start": int(stamp(i).timestamp()),
                    "end": int(stamp(j).timestamp()),
                    "day": False,
                }
                for i, j in ((8, 10), (10, 12))
            ],
        )
        self.assertEqual(self.read(response(a, b), self.accept("a", a))["rows"], [])
        self.assertEqual(
            self.read(response(b), pins)["rows"][0]["period"]["start"],
            stamp(9).timestamp(),
        )

    def test_invalid_review_is_rejected(self):
        for decisions in (["a"], {"a": "x"}, {"0" * 64: 1}):
            with self.assertRaises(ValueError):
                self.read(response(slot("a", 8, 9)), decisions)

    def test_one_original_per_identity(self):
        x = self.read(
            response(
                slot("a", 8, 9),
                slot("b", 9, 10, memo="Blocked by Notion Calendar"),
                slot("c", 10, 11, title="Busy"),
                slot("d", 12, 13),
            )
        )
        self.assertEqual((len(x["rows"]), x["copies"], x["inactive"]), (1, 2, 1))
        y = self.read(response(slot("a", 11, 12)))
        self.assertEqual(x["rows"][0]["key"], y["rows"][0]["key"])
        self.assertNotIn("Workshop", str(x))
        self.assertNotIn(account, str(x))

    def test_overlap_is_not_inferred(self):
        x = self.read(response(slot("a", 9, 11), slot("b", 10, 11), slot("c", 10, 11)))
        self.assertEqual((x["review"], len(x["held"]), x["rows"]), (3, 3, []))

    def test_untrustworthy_or_partial_input(self):
        a = slot("a", 8, 9)
        for text in (
            response(a, a),
            response(a).replace("1 events", "2 events"),
            response(a) + "\nMore results",
            response(a).replace(account, "other@example.org"),
            response(a).replace("ID:", "Identity:"),
        ):
            with self.assertRaises(ValueError):
                self.read(text)
        for text in ("", "primary: error", "primary\n - 2027-01-01T08:00:00Z"):
            with self.assertRaises(ValueError):
                freebusy(text, start, end)

    def test_free_busy_range(self):
        window = freebusy(
            "primary\n- 2027-01-01T08:00:00Z through 2027-01-01T12:00:00Z", start, end
        )
        self.assertEqual(window, [(stamp(8).timestamp(), stamp(12).timestamp())])


if __name__ == "__main__":
    unittest.main()
