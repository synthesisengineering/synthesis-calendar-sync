"""Settings exercised through the scheduled worker on the same installed code."""

import itertools
import json
import unittest
from copy import deepcopy
from unittest.mock import patch

import google_direction as g
import google_mesh as mesh
import paired
import paired_settings as settings
import test_automatic_return as scheduled
from test_google_direction import event
from test_google_mesh import Account


class Routes(unittest.TestCase):
    def setUp(self):
        runner = self.runner = scheduled.Scheduled()
        runner.setUp()
        self.addCleanup(runner.doCleanups)
        self.providers = runner.calendars + [Account("d"), Account("e")]
        self.a, self.b, self.c, self.d, self.e = [s.name for s in self.providers]
        self.looked_up = []

        def lookup(local, zone, **_):
            self.looked_up.extend(a for a in local["accounts"] if a)
            return [
                next((c for c in self.providers if c.name == address), None)
                for address in local["accounts"]
            ]

        runner.connect.side_effect = lookup
        self.choices = self.request("travel", "show")["settings"]

    def request(self, device, action, **kwargs):
        runner = self.runner
        root = runner.roots[device]

        class Coordinator:
            def call(self, op, **args):
                jobs = runner.jobs
                if op == "configure":
                    plan = deepcopy(args["plan"])
                    if args["accept"]:
                        assert (
                            jobs["proposal"]["by"] != device
                            and jobs["proposal"]["plan"] == plan
                        )
                        jobs["journal"] = settings.expand(jobs["journal"], plan)
                        del jobs["proposal"]
                    else:
                        assert not jobs.get("proposal")
                        jobs["proposal"] = {
                            "by": device,
                            "plan": plan,
                            "until": runner.now + 1800,
                        }
                elif op == "cancel_configuration":
                    del jobs["proposal"]
                else:
                    assert op == "inspect"
                return {"jobs": deepcopy(jobs), "now": runner.now}

        with patch.object(paired, "ROOT", root):
            return settings.control(
                paired,
                mesh.load(root / "local.json"),
                Coordinator(),
                {"action": action, **kwargs},
            )

    def configure(self):
        before = deepcopy(self.runner.jobs["journal"])
        for device in ("travel", "home"):
            checked = self.request(device, "preview", settings=self.choices)
            self.assertEqual(before, self.runner.jobs["journal"])
            out = self.request(
                device,
                "approve",
                settings=self.choices,
                approval=checked["approval"],
                accept=checked["accept"],
            )
            self.assertEqual(out["active"], device == "home")
            if device == "travel":
                self.assertEqual(before, self.runner.jobs["journal"])
        self.assertNotIn("@", json.dumps(self.runner.jobs["journal"]))
        return out

    def test_new_primary_remove_reorder_reinstate_and_expiry(self):
        r = self.runner
        self.providers[3].items["fixture"] = event("fixture", 300, 340)
        self.providers[0].items["added"] = event("added", 440, 455)
        self.choices["calendars"].append(self.d)
        self.choices["directions"].extend([[self.d, self.a], [self.a, self.d]])
        self.choices["calendars"].reverse()
        self.configure()
        self.assertEqual(r.tick("travel")["role"], "standby")
        first = r.tick("home")
        self.assertGreater(first["writes"], 0)
        self.assertEqual(len(first["google"]), 4)
        self.assertEqual(len(first["routing"]["directions"]), 7)
        self.assertNotIn("@", json.dumps(first))
        self.assertEqual(r.tick("home")["writes"], 0)
        original = deepcopy([s.items for s in self.providers])
        self.choices["directions"] = [
            p for p in self.choices["directions"] if self.d not in p
        ]
        self.choices["calendars"].remove(self.d)
        self.configure()
        self.looked_up.clear()
        r.now += 1000
        self.assertEqual(r.tick("travel")["writes"], 0)
        self.assertNotIn(self.d, self.looked_up)
        self.assertTrue(r.tick("home")["handback"])
        self.assertEqual(r.tick("home")["writes"], 0)
        self.assertEqual(original, [s.items for s in self.providers])
        self.choices["calendars"].append(self.d)
        self.choices["directions"].extend([[self.d, self.a], [self.a, self.d]])
        self.configure()
        self.assertEqual(r.tick("home")["writes"], 0)
        self.assertEqual(original, [s.items for s in self.providers])

    def test_approval_is_inert_and_bound_to_both_macs_and_exact_preview(self):
        choices = self.choices
        choices["directions"].append([self.c, self.b])
        checked = self.request("travel", "preview", settings=choices)
        for k in ("running", "pending"):
            self.runner.jobs[k] = True
            with self.assertRaises(g.Halt):
                self.request(
                    "travel",
                    "approve",
                    settings=choices,
                    approval=checked["approval"],
                    accept=False,
                )
            self.runner.jobs[k] = False if k == "running" else None
        self.runner.jobs["generation"] += 1
        with self.assertRaises(g.Halt):
            self.request(
                "travel",
                "approve",
                settings=choices,
                approval=checked["approval"],
                accept=False,
            )
        new = self.request("travel", "preview", settings=choices)
        self.request(
            "travel",
            "approve",
            settings=choices,
            approval=new["approval"],
            accept=False,
        )
        with self.assertRaises(g.Halt):
            self.request("travel", "preview", settings=choices)
        self.assertEqual(
            self.request("home", "show")["suggested"]["directions"][-1],
            [self.c, self.b],
        )
        self.providers[2].items["later"] = event("later", 600, 620)
        with self.assertRaises(g.Halt):
            self.request("home", "preview", settings=choices)
        self.request("travel", "cancel", approval=new["approval"])
        self.assertNotIn("routing", self.runner.jobs["journal"]["policy"])

    def test_no_directions_or_accounts_reads_no_provider(self):
        self.choices = {"calendars": [], "directions": [], "protected": []}
        self.configure()
        self.looked_up.clear()
        report = self.runner.tick("home")
        self.assertEqual(report["writes"], 0)
        self.assertEqual(report["routing"]["directions"], [])
        self.assertFalse(self.looked_up)
        self.assertFalse(self.runner.cloud_writes)

    def test_empty_new_destination_and_incomplete_or_duplicate_settings(self):
        self.choices["calendars"].append(self.e)
        self.choices["directions"].append([self.b, self.e])
        for change in [
            [self.b, self.e],
            [self.e, self.e],
            [self.d, self.a],
            ["icloud", self.a],
        ]:
            invalid = deepcopy(self.choices)
            invalid["directions"].append(change)
            with self.assertRaises(g.Halt):
                self.request("travel", "preview", settings=invalid)
        self.configure()
        self.assertGreater(self.runner.tick("home")["writes"], 0)
        self.assertTrue(self.providers[-1].items)
        self.assertEqual(self.runner.tick("home")["writes"], 0)

    def test_shared_slot_replacement_does_not_create_a_duplicate(self):
        self.choices["directions"].append([self.c, self.b])
        self.configure()
        self.providers[0].items["one"] = event("one", 480, 510)
        self.runner.tick("home")
        saved = deepcopy(self.providers[1].items)
        del self.providers[0].items["one"]
        self.providers[2].items["two"] = event("two", 480, 510)
        self.runner.tick("home")
        self.assertEqual(self.providers[1].items, saved)
        self.runner.now += 620
        self.runner.tick("home")
        self.assertEqual(self.providers[1].items, saved)

    def test_removed_connection_does_not_freeze_an_unrelated_cancellation(self):
        self.providers[0].items["later"] = event("later", 350, 380)
        self.choices["directions"].append([self.c, self.b])
        self.configure()
        self.runner.tick("home")
        self.choices["directions"].remove([self.c, self.b])
        self.configure()
        del self.providers[0].items["later"]
        self.runner.tick("home")
        self.runner.now += 610
        self.runner.tick("home")
        report = self.runner.tick("home")
        self.assertEqual(report["writes"], 0)
        self.assertFalse(
            any(
                g.period(x, self.runner_zone())[0]
                == g.period(event("time", 350, 380), self.runner_zone())[0]
                for x in self.providers[1].items.values()
            )
        )

    def test_partial_overlap_with_a_second_source_is_split_once(self):
        self.providers[0].items["x"] = event("x", 300, 350)
        self.providers[3].items["y"] = event("y", 325, 370)
        self.choices["calendars"].append(self.d)
        self.choices["directions"].extend([[self.d, self.b], [self.d, "icloud"]])
        self.configure()
        self.runner.tick("home")
        self.assertEqual(self.runner.tick("home")["writes"], 0)
        cloud = sorted(
            (r["period"]["start"], r["period"]["end"])
            for r in self.runner.cloud.values()
        )
        self.assertTrue(all(b <= c for (_, b), (c, _) in itertools.pairwise(cloud)))
        target = [
            g.period(x, self.runner_zone())
            for x in self.providers[1].items.values()
            if g.TAG in x.get("extendedProperties", {}).get("private", {})
        ]
        self.assertEqual(
            sum(b - a for a, b in target), sum(b - a for a, b in g.union(target))
        )
        self.assertIn(
            g.period(event("span", 300, 370), self.runner_zone()), g.union(target)
        )

    @staticmethod
    def runner_zone():
        from test_google_direction import ZONE

        return ZONE

    def test_missing_local_binding_stops_before_contacts_or_writes(self):
        self.configure()
        plan = self.runner.jobs["journal"]["policy"]["routing"]
        root = self.runner.roots["home"]
        f = settings.choice(root, plan["proof"])
        data = mesh.load(f)
        data["addresses"].reverse()
        g.atomic(f, data)
        self.looked_up.clear()
        self.runner.tick("home", fail=True)
        self.assertEqual(self.looked_up, [])
        self.assertFalse(self.runner.actions)
