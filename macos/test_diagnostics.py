"""Observe the actual worker while the opposite path is deliberately held."""

import json
import sys
import threading
import unittest
from unittest.mock import patch

import google_direction as g
import paired
import test_automatic_return as fixtures


class DiagnosticIsolation(unittest.TestCase):
    def setUp(self):
        self.sim = fixtures.Scheduled(
            "test_scheduled_takeover_renewal_automatic_return_and_repeat"
        )
        self.sim.setUp()
        self.addCleanup(self.sim.doCleanups)

    def test_status_even_during_scheduled_work_uses_only_last_real_result(self):
        s = self.sim
        s.tick("travel")
        root = s.roots["travel"]
        original = (root / "status.json").read_bytes()
        with (
            patch.object(paired, "ROOT", root),
            paired.locked([root]),
            patch.object(
                paired.Bridge, "call", side_effect=AssertionError("live call")
            ),
            patch.object(sys, "argv", ["paired.py", "status"]),
        ):
            self.assertEqual(paired.main(), 0)
            self.assertEqual(paired.last_scheduled_check()["role"], "standby")
            self.assertEqual((root / "status.json").read_bytes(), original)
            self.assertFalse((root / "inspection.json").exists())
            s.now += 900
            self.assertIn("overdue", paired.last_scheduled_check()["error"])
            g.atomic(
                root / "status.json",
                {"error": "private input", "at": s.now, "mode": "sync"},
            )
            self.assertEqual(paired.main(), 1)
            self.assertNotIn("private input", json.dumps(paired.last_scheduled_check()))

    def test_diagnostics_dont_occupy_any_scheduled_slot(self):
        # A diagnostic is blocked at the live inspection while the actual
        # scheduled entry point runs in the main thread on the same profile.
        s = self.sim
        for device in ("home", "travel"):
            for action in ("compare", "compare-source", "access"):
                with self.subTest(device=device, action=action):
                    self.overlap(s, device, action)

    def overlap(self, s, device, action):
        root = s.roots[device]
        wait = threading.Event()
        entered = threading.Event()
        results = []
        original = paired.Bridge.call

        def blocked(bridge, op, **params):
            if not bridge.scheduled:
                self.assertEqual(op, "inspect")
                entered.set()
                if not wait.wait(5):
                    raise AssertionError("scheduled call did not finish")
                raise g.Halt("offline diagnostic")
            return original(bridge, op, **params)

        with (
            patch.object(paired, "ROOT", root),
            patch.object(paired.Bridge, "call", blocked),
        ):
            with patch.object(sys, "argv", ["paired.py", action]):
                thread = threading.Thread(target=lambda: results.append(paired.main()))
                thread.start()
                self.assertTrue(entered.wait(3))
            try:
                tick = s.tick(device)
                self.assertEqual(
                    tick["role"], "writer" if device == "home" else "standby"
                )
                self.assertFalse(tick.get("pending"))
                self.assertTrue(thread.is_alive())
            finally:
                wait.set()
                thread.join(5)
        self.assertEqual(results, [1])
        self.assertEqual(paired.mesh.load(root / "status.json"), tick)
        self.assertEqual(paired.mesh.load(root / "inspection.json")["mode"], action)

    def test_diagnostic_binary_is_pinned_and_never_receives_a_write(self):
        s = self.sim
        root = s.roots["travel"]
        binary = root / "bin" / "calendar-inspect"
        binary.parent.mkdir()
        binary.write_bytes(b"verified inspection command")
        local = paired.mesh.load(root / "local.json")
        local["inspectionHash"] = paired.sha(binary.read_bytes())
        g.atomic(root / "local.json", local)
        commands = []

        def inspect(command, *, input, **kw):
            commands.append((command[0], json.loads(input)["action"]["op"]))
            return s.authority([str(paired.BIN), *command[1:]], input=input, **kw)

        with (
            patch.object(paired, "ROOT", root),
            patch.object(paired.subprocess, "run", inspect),
        ):
            b = paired.Bridge(local)
            b.call("inspect")
            self.assertEqual(commands, [(str(binary), "inspect")])
            binary.write_bytes(b"unexpected binary")
            with self.assertRaises(g.Halt):
                b.call("inspect")
            self.assertEqual(len(commands), 1)
            self.assertEqual(s.tick("travel")["role"], "standby")
            self.assertEqual(commands[-1], (str(paired.BIN), "inspect"))
            self.assertEqual(s.actions, [])

    def test_comparison_discards_a_changed_authority(self):
        s = self.sim
        root = s.roots["travel"]
        previous = s.tick("travel")

        def compare(action, local, bridge):
            bridge.call("inspect")
            s.sequence += 1
            return {"writes": 0}

        with (
            patch.object(paired, "ROOT", root),
            patch.object(sys, "argv", ["paired.py", "compare"]),
            patch.object(paired, "cycle", compare),
        ):
            self.assertEqual(paired.main(), 1)
        self.assertIn("advanced", paired.mesh.load(root / "inspection.json")["error"])
        self.assertEqual(paired.mesh.load(root / "status.json"), previous)
        self.assertEqual(s.actions, [])

    def test_a_second_writer_is_still_excluded(self):
        s = self.sim
        root = s.roots["home"]
        with paired.locked([root]), self.assertRaises(BlockingIOError):
            s.tick("home")
        self.assertEqual(s.actions, [])
