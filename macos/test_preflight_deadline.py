"""Exercise a stuck connection through the actual scheduled entry point."""

import os
import signal
import time
import unittest
from copy import deepcopy
from unittest.mock import patch

import google_direction as g
import paired
import test_automatic_return
from test_google_direction import event


class ScheduledDeadline(unittest.TestCase):
    def setUp(self):
        self.fixture = test_automatic_return.Scheduled(
            "test_scheduled_takeover_renewal_automatic_return_and_repeat"
        )
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)

    def test_blocked_open_releases_the_lock_without_taking_control(self):
        s = self.fixture
        self.assertEqual(s.tick("home")["writes"], 0)
        s.now += 901
        initial = deepcopy(s.jobs)
        before = deepcopy([cal.items for cal in s.calendars])
        prior = list(s.actions)
        pipe, writer = os.pipe()
        self.addCleanup(os.close, pipe)
        self.addCleanup(os.close, writer)
        started = time.monotonic()
        with patch.object(paired, "READ_SECONDS", 0.05):
            s.connect.side_effect = lambda *_: os.read(pipe, 1)
            result = s.tick("travel", fail=True)
        self.assertLess(time.monotonic() - started, 3)
        self.assertIn("timed out", result["error"])
        self.assertEqual(s.jobs, initial)
        self.assertEqual(s.actions, prior)
        self.assertEqual(before, [cal.items for cal in s.calendars])
        self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))
        self.assertEqual(signal.getsignal(signal.SIGALRM), signal.SIG_DFL)
        s.connect.side_effect = None
        s.now += 300
        s.calendars[0].items["new"] = event("new", 240, 270)
        self.assertGreater(s.tick("travel")["writes"], 0)
        self.assertEqual(s.jobs["holder"], "travel")
        snapshot = deepcopy([cal.items for cal in s.calendars])
        self.assertEqual(s.tick("travel")["writes"], 0)
        self.assertTrue(s.tick("home")["handback"])
        self.assertEqual(s.tick("home")["writes"], 0)
        self.assertEqual(s.jobs["holder"], "home")
        self.assertEqual(snapshot, [cal.items for cal in s.calendars])

    def test_delayed_read_and_suppressed_interrupt_cannot_start_a_write(self):
        s = self.fixture
        initial = deepcopy(s.jobs)

        def delayed(*_args, **_kwargs):
            try:
                signal.raise_signal(signal.SIGALRM)
            except paired._ReadExpired:
                return []

        with patch.object(paired.mesh, "read_window", delayed):
            self.assertIn("timed out", s.tick("home", fail=True)["error"])
        self.assertEqual(s.jobs, initial)
        self.assertEqual(s.actions, [])
        self.assertEqual(s.tick("home")["writes"], 0)

    def test_expired_read_never_starts_and_manual_action_has_no_timer(self):
        seen = []
        with self.assertRaises(g.Halt):
            paired.read_before_sync(time.monotonic() - 1, seen.append, 1)
        self.assertEqual(seen, [])
        paired.read_before_sync(None, seen.append, 2)
        self.assertEqual(seen, [2])

    def test_no_alarm_during_lease_change_or_provider_mutation(self):
        s = self.fixture
        authority = s.authority

        def check(*args, **kwargs):
            self.assertEqual(signal.getitimer(signal.ITIMER_REAL), (0, 0))
            return authority(*args, **kwargs)

        s.calendars[1].items["new"] = event("new", 360, 395)
        with patch.object(paired.subprocess, "run", check):
            self.assertGreater(s.tick("home")["writes"], 0)
        self.assertIn(("home", "issue"), s.actions)
        self.assertEqual(s.tick("home")["writes"], 0)
