"""Synthetic inputs only. No account, network, calendar store or subprocess."""
import datetime as dt
import unittest
from google_source import events, freebusy

start = dt.datetime(2027, 1, 1, tzinfo=dt.timezone.utc)
end = start + dt.timedelta(days=30)
account = "person@example.org"


def stamp(hour):
    return start + dt.timedelta(hours=hour)


def response(*items):
    return f"Found {len(items)} events from calendar 'primary' for {account}:\n" + "\n".join(items)


def slot(uid, a, b, title="Workshop", memo=""):
    return (f'- "{title}" (Starts: {stamp(a).isoformat()} [UTC], Ends: {stamp(b).isoformat()} [UTC])\n'
            f'  Description: {memo}\n  ID: {uid} | Link: https://example.org/calendar/{uid}')


class GoogleSourceTests(unittest.TestCase):
    def read(self, text):
        return events(text, account, start, end, int(start.timestamp()),
                      [(stamp(8).timestamp(), stamp(12).timestamp())])

    def test_one_original_per_identity(self):
        x = self.read(response(slot("a", 8, 9), slot("b", 9, 10, memo="Blocked by Notion Calendar"),
                               slot("c", 10, 11, title="Busy"), slot("d", 12, 13)))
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
        for text in (response(a, a), response(a).replace("1 events", "2 events"), response(a) + "\nMore results",
                     response(a).replace(account,"other@example.org"), response(a).replace("ID:", "Identity:")):
            with self.assertRaises(ValueError):
                self.read(text)
        for text in ("", "primary: error", "primary\n - 2027-01-01T08:00:00Z"):
            with self.assertRaises(ValueError):
                freebusy(text, start, end)

    def test_free_busy_range(self):
        window = freebusy("primary\n- 2027-01-01T08:00:00Z through 2027-01-01T12:00:00Z", start, end)
        self.assertEqual(window, [(stamp(8).timestamp(), stamp(12).timestamp())])


if __name__ == "__main__":
    unittest.main()
